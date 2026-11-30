//! The protocol boundary, in both directions.
//!
//! Out is the single shared stdout writer. Both the protocol thread and the playback thread speak
//! JSON-lines to one stream, serialized by a mutex so frames never interleave.
//!
//! In is the decode step and the decisions built on it. Decode owns what a line means: a line that is
//! not JSON is skipped, a frame type with no arm here is skipped, and a panel frame naming another
//! extension's panel is skipped, because only this extension's panel is this extension's business. What
//! comes back is typed, one variant per frame we can receive. The host documents ten
//! (`~/.local/state/zot/docs/extensions.md`); we can receive seven, because `hello` advertises commands,
//! events, panels and panel resize and registers no tool and asks for no interception. Dispatch decides
//! from a typed frame and the run's state, and hands back the actions the loop has to perform: a frame to
//! write, a request for the speaking loop. It writes and sends nothing itself, so it holds no writer and
//! no sender.
//!
//! An `event` frame's name is kept as text rather than made into variants: the host states that event
//! fields are additive under protocol version 1 and that clients must tolerate unknown fields and event
//! names, and it sends names this extension never subscribed to.

use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use zot_speaks::queue::Request;
use zot_speaks::settings::Settings;

use crate::Session;
use crate::panel::{KeyOutcome, PANEL_ID, Preview};

pub struct Out {
    w: Mutex<BufWriter<io::Stdout>>,
}

impl Out {
    pub fn new() -> Arc<Self> {
        Arc::new(Out {
            w: Mutex::new(BufWriter::new(io::stdout())),
        })
    }

    pub fn send(&self, frame: &Value) {
        if let Ok(mut w) = self.w.lock() {
            if serde_json::to_writer(w.by_ref(), frame).is_err() {
                return; // zot closed the pipe; the run loop notices on read
            }
            let _ = w.write_all(b"\n");
            let _ = w.flush();
        }
    }

    pub fn notify(&self, level: &str, message: &str) {
        self.send(&json!({"type": "notify", "level": level, "message": message}));
    }
}

/// One frame the host sent us, already read. A variant carries what this extension acts on; a field it
/// never reads is not carried.
pub enum Inbound {
    HelloAck {
        data_dir: Option<String>,
        extension_dir: Option<String>,
        cwd: Option<String>,
    },
    Event {
        name: String,
        cwd: Option<String>,
        session_id: String,
        text: Option<String>,
        stop: String,
    },
    Command {
        id: String,
        name: String,
        args: String,
    },
    Panel(PanelIn),
    Shutdown,
}

/// The panel's three frames: the only ones whose decisions `dispatch` made before the event and command
/// frames joined it.
pub enum PanelIn {
    Resize { width: u64 },
    Key { key: String, text: String },
    Close,
}

impl From<PanelIn> for Inbound {
    fn from(frame: PanelIn) -> Self {
        Inbound::Panel(frame)
    }
}

/// What a decision asks the run loop to do. `Frame` is spelled by whoever decided it — the panel module
/// builds its own two, so this seam hands over a tree it did not write.
pub enum Action {
    Frame(Value),
    Enqueue(Request),
}

/// One line off stdin, read. `None` is the skip: a line that is not JSON, a frame type nobody here
/// handles, a panel frame belonging to another panel, or a frame missing the field its arm would act on.
pub fn decode(line: &str) -> Option<Inbound> {
    let frame: Value = serde_json::from_str(line).ok()?;
    match frame.get("type").and_then(Value::as_str)? {
        "hello_ack" => Some(Inbound::HelloAck {
            data_dir: text(&frame, "data_dir"),
            extension_dir: text(&frame, "extension_dir"),
            cwd: text(&frame, "cwd"),
        }),
        "event" => Some(Inbound::Event {
            name: text(&frame, "event").unwrap_or_default(),
            cwd: text(&frame, "cwd"),
            session_id: text(&frame, "session_id").unwrap_or_default(),
            text: text(&frame, "text"),
            stop: text(&frame, "stop").unwrap_or_default(),
        }),
        "command_invoked" => Some(Inbound::Command {
            id: text(&frame, "id").unwrap_or_default(),
            name: text(&frame, "name").unwrap_or_default(),
            args: text(&frame, "args").unwrap_or_default(),
        }),
        "panel_resize" => {
            ours(&frame)?;
            Some(Inbound::Panel(PanelIn::Resize {
                width: frame.get("width").and_then(Value::as_u64)?,
            }))
        }
        "panel_key" => {
            ours(&frame)?;
            Some(Inbound::Panel(PanelIn::Key {
                key: text(&frame, "key").unwrap_or_default(),
                text: text(&frame, "text").unwrap_or_default(),
            }))
        }
        "panel_close" => {
            ours(&frame)?;
            Some(Inbound::Panel(PanelIn::Close))
        }
        "shutdown" => Some(Inbound::Shutdown),
        _ => None,
    }
}

fn text(frame: &Value, key: &str) -> Option<String> {
    frame.get(key).and_then(Value::as_str).map(String::from)
}

/// Whether a panel frame is about the panel this extension shows.
fn ours(frame: &Value) -> Option<()> {
    if frame.get("panel_id").and_then(Value::as_str) == Some(PANEL_ID) {
        Some(())
    } else {
        None
    }
}

/// What every frame means: the frames to write, and the requests for the speaking thread, in the order
/// they should leave. Nothing here writes to the host or to the queue; `main.rs` does that from what
/// this returns. A panel frame is a frame, so the panel's units below hand theirs in without naming the
/// variant.
pub fn dispatch(frame: impl Into<Inbound>, state: &mut Session) -> Vec<Action> {
    match frame.into() {
        Inbound::HelloAck {
            data_dir,
            extension_dir,
            cwd,
        } => hello_actions(data_dir, extension_dir, cwd, state),
        Inbound::Panel(panel_frame) => panel_actions(panel_frame, state),
        Inbound::Event {
            name,
            cwd,
            session_id,
            text,
            stop,
        } => {
            let mut actions = Vec::new();
            // Every lifecycle notification carries the cwd it happened in; sessions can move between
            // projects, so the scoping follows the event rather than startup. An open panel has to
            // follow too, or its arrows would edit the project we opened it in rather than the one
            // being spoken for, with no way to see that.
            if let Some(cwd) = cwd {
                let cwd = PathBuf::from(cwd);
                if state.project != cwd {
                    state.project = cwd;
                    if state.panel_open {
                        state.panel.set_project(state.project.clone());
                        actions.push(repaint(state));
                    }
                }
            }
            actions.extend(match name.as_str() {
                // The host fires this the moment it accepts what the user typed, before the input is
                // appended or queued. An utterance still playing then answers a message the user has
                // already moved past, so it is cut off exactly the way `/tts stop` is — and silently,
                // because typing the message is the reason and needs no note about it. This covers
                // every kind of talk: an auto-spoken answer, a `/tts`, a panel audition.
                "user_prompt_submit" => vec![Action::Enqueue(Request::Stop)],
                "assistant_message" => {
                    if let Some(text) = text {
                        state.messages.lock().unwrap().record(&session_id, &text);
                    }
                    Vec::new()
                }
                // `turn_end` fires after every model step, so its stop reason is what separates the
                // answer worth reading out from a step that asked for a tool and carried on working.
                // The host's names are its own, not the provider's: zot reports the final step as `end`
                // (the installed host docs still show `end_turn`), so the gate lists the reasons that
                // mean "not finished" and treats the rest as an answer.
                "turn_end" if is_final_stop(&stop) => auto_speak_actions(state, &session_id),
                _ => Vec::new(),
            });
            actions
        }
        Inbound::Command { id, name, args } => command_actions(&id, &name, &args, state),
        Inbound::Shutdown => vec![
            Action::Frame(json!({"type": "shutdown_ack"})),
            Action::Enqueue(Request::Stop),
            Action::Enqueue(Request::Exit),
        ],
    }
}

/// The handshake's answer: what the run becomes once the host has named its directories, and the four
/// frames that register this extension with it. The settings store is bound here, because this is the
/// first moment a directory exists to bind it to.
fn hello_actions(
    data_dir: Option<String>,
    extension_dir: Option<String>,
    cwd: Option<String>,
    state: &mut Session,
) -> Vec<Action> {
    let dir = data_dir.as_deref().or(extension_dir.as_deref());
    if let Some(dir) = dir {
        state.store.bind(Path::new(dir));
    }
    // The extension process runs from its own directory, so the project path has to come from the
    // host rather than the working directory.
    if let Some(cwd) = cwd {
        state.project = PathBuf::from(cwd);
    }
    let mut loaded = state.store.read();
    if let Some(fault) = state.store.fault() {
        crate::log_settings_fault(fault);
    }
    state.panel.set_fault(state.store.sentence());
    // Seed a concrete voice so the picker and `/tts` show one that exists locally.
    let mut seeded = false;
    if loaded.voice.is_empty()
        && let Some(first) = state.available.first()
    {
        loaded.voice = first.name.clone();
        seeded = true;
    }
    *state.settings.lock().unwrap() = loaded.clone();
    // Persist the seeded defaults so a valid settings.json exists from the very first run (not only
    // after a panel edit), keeping the chosen default across restarts. A run that cannot save at all —
    // no directory, or a file that would not read — is not a reason to write defaults over whatever
    // the user has there.
    if seeded
        && !state.store.blocks_saving()
        && let Err(fault) = state.store.write(&loaded)
    {
        crate::log_settings_fault(&fault);
    }

    vec![
        Action::Frame(json!({
            "type": "register_command",
            "name": "tts",
            "description": "speak the last agent message (or given text) via Phonon; `/tts stop` cuts it off",
        })),
        Action::Frame(json!({
            "type": "register_command",
            "name": "tts-settings",
            "description": "pick voice, volume, speed, temperature and auto-speak; the voice picker previews each voice as you browse, volume and speed changes audition the current voice, the Temperature row explains itself out loud while it is selected, `f` pins favorites, and the arrows on Auto speak step it off -> this project -> every project, where speaking the last agent message at the end of a turn is what changes",
        })),
        Action::Frame(json!({
            "type": "subscribe",
            "events": ["assistant_message", "turn_end", "user_prompt_submit"],
        })),
        Action::Frame(json!({"type": "ready"})),
    ]
}

/// What the panel's three frames mean. The panel decides what a key does; this turns that into the
/// settings edit, the frames and the requests. State changes are made in place, because the frame that
/// answers a key is built from them.
fn panel_actions(frame: PanelIn, state: &mut Session) -> Vec<Action> {
    match frame {
        PanelIn::Resize { width } => {
            // The layout is held even while no panel is showing, so the next one opens at this width.
            state.panel.set_width(width);
            if state.panel_open {
                vec![repaint(state)]
            } else {
                Vec::new()
            }
        }
        PanelIn::Key { key, text } => {
            if !state.panel_open {
                return Vec::new(); // a key with nothing showing is not an answer we owe
            }
            match state.panel.on_key(&key, &text) {
                KeyOutcome::Continue { changed, preview } => {
                    if changed {
                        commit(state);
                    }
                    let mut actions = vec![repaint(state)];
                    if let Some(preview) = preview {
                        actions.extend(preview_actions(state, preview));
                    }
                    actions
                }
                KeyOutcome::Close => {
                    state.panel_open = false;
                    // An audition outlives its panel unless we cut it off on the way out.
                    vec![
                        Action::Enqueue(Request::Stop),
                        Action::Frame(json!({"type": "panel_close", "panel_id": PANEL_ID})),
                    ]
                }
            }
        }
        PanelIn::Close => {
            state.panel_open = false;
            vec![Action::Enqueue(Request::Stop)] // closing from the host ends the audition too
        }
    }
}

/// The panel's own body, written by the panel module. Refreshed from the store on every one, so a
/// redraw cannot hide a settings fault.
fn repaint(state: &mut Session) -> Action {
    let fault = state.store.sentence();
    Action::Frame(state.panel.repaint(fault))
}

/// A settings edit the user just made: live for this run either way, and written when the file is open
/// to us. Writing over a file we could not read would replace the user's settings with ours.
fn commit(state: &mut Session) {
    let snapshot = state.panel.settings().clone();
    *state.settings.lock().unwrap() = snapshot.clone();
    if !state.store.blocks_saving()
        && let Err(fault) = state.store.write(&snapshot)
    {
        crate::log_settings_fault(&fault);
    }
}

/// What the panel asked to be said, as requests. The panel schedules no audio and owns no timer. These
/// requests share the queue with `/tts`, which is what makes a new audition cut off the previous one
/// instead of queueing behind it.
fn preview_actions(state: &mut Session, preview: Preview) -> Vec<Action> {
    let base = state.settings.lock().unwrap().clone();
    match preview {
        Preview::Voice { voice, text } => audition(text, voice, base),
        Preview::LastMessage { voice } => {
            let newest = state.messages.lock().unwrap().newest.clone();
            audition(newest, voice, base)
        }
        Preview::Explain { voice, text } => {
            // Only the voice travels with a repeated line: the speaking thread reads the rest of the
            // settings again before each repetition, which is how a temperature you just stepped is
            // heard in the next sentence.
            vec![Action::Enqueue(Request::Loop { text, voice })]
        }
        Preview::Silence => vec![Action::Enqueue(Request::Stop)],
    }
}

/// An audition changes only the voice; volume and temperature stay as the settings hold them. Nothing
/// to audition still has to leave the panel quiet.
fn audition(text: String, voice: String, base: Settings) -> Vec<Action> {
    if text.trim().is_empty() {
        return vec![Action::Enqueue(Request::Stop)];
    }
    vec![Action::Enqueue(Request::Play {
        text,
        settings: Settings { voice, ..base },
    })]
}

/// What a slash command means. `/tts` and `/tts stop` answer with the command's own response and the
/// note the user sees while the speaking thread gets the request; `/tts-settings` shows the panel,
/// because opening it is the command's doing rather than the panel module's.
fn command_actions(id: &str, name: &str, args: &str, state: &mut Session) -> Vec<Action> {
    match name {
        "tts" => tts_actions(id, args, state),
        "tts-settings" => {
            state.panel.set_project(state.project.clone());
            state.panel.open(&state.settings.lock().unwrap().clone());
            state.panel_open = true;
            let fault = state.store.sentence();
            vec![Action::Frame(state.panel.open_response(id, fault))]
        }
        other => vec![Action::Frame(json!({
            "type": "command_response",
            "id": id,
            "error": format!("unknown command '{other}'"),
        }))],
    }
}

/// `/tts [text]` and `/tts stop`. Every message here is a note: the host shows it in the notes area,
/// where it already carries this extension's name, so none of them names the extension (ADR-0049). The
/// audio goes through the speaking thread, and the ack stands for what the command believed, so one
/// that spoke nothing owes no ack.
fn tts_actions(id: &str, args: &str, state: &mut Session) -> Vec<Action> {
    let display = |message: &str| {
        Action::Frame(json!({
            "type": "command_response",
            "id": id,
            "action": "display",
            "display": message,
        }))
    };

    if args == "stop" {
        // Report what we believed was happening; the speaking thread does the cooperative stop.
        let was_playing = state.playing.load(Ordering::SeqCst);
        return vec![
            display(if was_playing {
                "stopped"
            } else {
                "nothing playing"
            }),
            Action::Enqueue(Request::Stop),
        ];
    }

    let (text, src) = if args.is_empty() {
        // `/tts` is the user asking for what they just read, which is the newest message in the
        // process regardless of which session wrote it.
        (
            state.messages.lock().unwrap().newest.clone(),
            "last message",
        )
    } else {
        (args.to_string(), "text")
    };
    if text.is_empty() {
        return vec![display("nothing to speak yet")];
    }

    // Snapshot the current settings so a `/tts` honours the latest panel edits. The note about what is
    // about to happen is spelled out here rather than sent through `Out::notify`, because a decision
    // returns values and writes nothing itself.
    let snapshot = state.settings.lock().unwrap().clone();
    vec![
        Action::Frame(json!({
            "type": "notify",
            "level": "info",
            "message": format!("synthesizing {src}…")
        })),
        // Reply immediately; audio is streamed on the speaking thread.
        Action::Frame(json!({"type": "command_response", "id": id, "action": "noop"})),
        Action::Enqueue(Request::Play {
            text,
            settings: snapshot,
        }),
    ]
}

/// Speak what the session that just finished last said, for projects that asked for it (`auto_speak`,
/// scoped per project — see `Settings::auto_speak_for`). Silent when the project has it off, or when
/// that session never produced a message: a message cached from another session is not this turn's
/// answer. The speaking thread reports the speech it starts, so this adds no notification of its own.
fn auto_speak_actions(state: &mut Session, session: &str) -> Vec<Action> {
    let snapshot = state.settings.lock().unwrap().clone();
    if !snapshot.auto_speak_for(&state.project) {
        return Vec::new();
    }
    let text = state
        .messages
        .lock()
        .unwrap()
        .for_session(session)
        .to_string();
    if text.trim().is_empty() {
        return Vec::new();
    }
    vec![Action::Enqueue(Request::Play {
        text,
        settings: snapshot,
    })]
}

/// Whether a `turn_end` stop reason means the agent finished its answer. `tool_use` means another
/// step follows; the failure reasons mean there is no finished answer to read out. Everything
/// else counts as an answer — including a stop name this extension has never seen — because
/// silently never speaking is the worse way to be wrong about a host's vocabulary.
fn is_final_stop(stop: &str) -> bool {
    !matches!(
        stop,
        "" | "tool_use" | "error" | "aborted" | "cancelled" | "refusal"
    )
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::Messages;
    use crate::panel::SettingsPanel;
    use zot_speaks::settings::SettingsStore;
    use zot_speaks::voices::VoiceInfo;

    fn voice(name: &str, ready: bool) -> VoiceInfo {
        VoiceInfo {
            name: name.to_string(),
            id: name.to_lowercase(),
            path: PathBuf::from(name),
            available: ready,
            language: Some("en".to_string()),
            locale: Some("en-US".to_string()),
            gender: None,
            age: None,
            description: None,
        }
    }

    /// A settings file we can read and write, in its own directory so one test cannot see another's.
    fn scratch_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("zot-speaks-wire-{label}"))
    }

    fn scratch(label: &str) -> PathBuf {
        let dir = scratch_path(label);
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A run's state, with a panel open at `label`'s directory. `None` keeps the store unbound, which is
    /// a run that cannot save at all.
    fn session(label: Option<&str>, newest: &str) -> Session {
        let mut panel = SettingsPanel::new(vec![voice("Maeve", true), voice("Alfie", false)]);
        panel.open(&Settings::default());
        let settings = Arc::new(Mutex::new(Settings::default()));
        let mut messages = Messages::default();
        messages.record("sess", newest);
        let mut store = SettingsStore::new();
        if let Some(label) = label {
            store.bind(&scratch(label));
        }
        Session {
            panel,
            panel_open: true,
            store,
            settings,
            messages: Arc::new(Mutex::new(messages)),
            project: PathBuf::from("/proj"),
            playing: Arc::new(AtomicBool::new(false)),
            available: vec![voice("Maeve", true)],
        }
    }

    fn frame_type(action: &Action) -> &str {
        match action {
            Action::Frame(frame) => frame.get("type").and_then(Value::as_str).unwrap_or(""),
            Action::Enqueue(_) => "enqueue",
        }
    }

    /// A frame the test expects to be a frame, for reading its fields.
    fn frame(action: &Action) -> &Value {
        match action {
            Action::Frame(frame) => frame,
            Action::Enqueue(_) => panic!("expected a frame"),
        }
    }

    fn frame_string<'a>(action: &'a Action, field: &str) -> Option<&'a str> {
        frame(action).get(field).and_then(Value::as_str)
    }

    /// An event frame with only the name and the cwd the arm acts on. An empty `stop` is what a frame
    /// without that field decodes to.
    fn event(name: &str, cwd: Option<&str>) -> Inbound {
        Inbound::Event {
            name: name.to_string(),
            cwd: cwd.map(String::from),
            session_id: "sess".to_string(),
            text: None,
            stop: String::new(),
        }
    }

    /// A `turn_end` carrying the stop reason the host would put on the wire.
    fn turn_end(stop: &str) -> Inbound {
        Inbound::Event {
            name: "turn_end".to_string(),
            cwd: None,
            session_id: "sess".to_string(),
            text: None,
            stop: stop.to_string(),
        }
    }

    fn command(name: &str, args: &str) -> Inbound {
        Inbound::Command {
            id: "req-1".to_string(),
            name: name.to_string(),
            args: args.to_string(),
        }
    }

    #[test]
    fn decode_hands_over_a_panel_key_as_its_own_fields() {
        let line =
            r#"{"type":"panel_key","panel_id":"zot-speaks-settings","key":"rune","text":"s"}"#;
        match decode(line) {
            Some(Inbound::Panel(PanelIn::Key { key, text })) => {
                assert_eq!(key, "rune");
                assert_eq!(text, "s");
            }
            _ => panic!("expected a panel key"),
        }
    }

    /// The skip lives here, so no arm decides alone whether a frame belongs to us.
    #[test]
    fn decode_skips_what_a_loop_should_not_act_on() {
        let mine = r#""panel_id":"zot-speaks-settings""#;
        for line in [
            "not json at all",
            r#"{"type":"brand_new_frame_type"}"#,
            r#"{"type":"panel_resize","panel_id":"another-extension","width":40}"#,
            r#"{"type":"panel_key","panel_id":"another-extension","key":"enter","text":""}"#,
            r#"{"type":"panel_close","panel_id":"another-extension"}"#,
            &format!(r#"{{"type":"panel_resize"{}}}"#, mine), // our panel, no width to act on
        ] {
            assert!(decode(line).is_none(), "{line} should be skipped");
        }
    }

    /// What the host invents or omits still arrives: an event name we never subscribed to, and a
    /// handshake naming its directories.
    #[test]
    fn decode_keeps_what_we_cannot_predict() {
        match decode(r#"{"type":"event","event":"some_new_event_name","cwd":"/tmp"}"#) {
            Some(Inbound::Event { name, cwd, .. }) => {
                assert_eq!(name, "some_new_event_name");
                assert_eq!(cwd.as_deref(), Some("/tmp"));
            }
            _ => panic!("an unknown event name must still decode"),
        }
        match decode(r#"{"type":"hello_ack","extension_dir":"/ext","cwd":"/proj"}"#) {
            Some(Inbound::HelloAck {
                data_dir,
                extension_dir,
                cwd,
            }) => {
                assert_eq!(data_dir, None);
                assert_eq!(extension_dir.as_deref(), Some("/ext"));
                assert_eq!(cwd.as_deref(), Some("/proj"));
            }
            _ => panic!("expected a handshake"),
        }
    }

    /// The layout is held even with nothing showing, and no frame is owed.
    #[test]
    fn a_resize_with_no_panel_open_answers_nothing() {
        let mut state = session(Some("resize-closed"), "");
        state.panel_open = false;
        assert!(dispatch(PanelIn::Resize { width: 40 }, &mut state).is_empty());
    }

    #[test]
    fn a_resize_while_open_answers_one_repaint() {
        let mut state = session(Some("resize-open"), "");
        let actions = dispatch(PanelIn::Resize { width: 40 }, &mut state);
        assert_eq!(actions.len(), 1);
        assert_eq!(frame_type(&actions[0]), "panel_render");
    }

    #[test]
    fn a_key_with_nothing_open_answers_nothing() {
        let mut state = session(Some("key-closed"), "");
        state.panel_open = false;
        assert!(
            dispatch(
                PanelIn::Key {
                    key: "enter".into(),
                    text: String::new()
                },
                &mut state
            )
            .is_empty()
        );
    }

    /// Backing out of the panel cuts off an audition and tells the host the panel is gone.
    #[test]
    fn closing_the_panel_cuts_the_audio_and_names_the_panel() {
        let mut state = session(Some("key-esc"), "");
        let actions = dispatch(
            PanelIn::Key {
                key: "esc".into(),
                text: String::new(),
            },
            &mut state,
        );
        assert!(!state.panel_open, "the panel is closed now");
        assert!(matches!(actions[0], Action::Enqueue(Request::Stop)));
        assert_eq!(frame_type(&actions[1]), "panel_close");
    }

    /// The host closing the panel is not a key we answer: we already showed it closed.
    #[test]
    fn the_host_closing_the_panel_asks_for_quiet_only() {
        let mut state = session(Some("host-close"), "");
        let actions = dispatch(PanelIn::Close, &mut state);
        assert_eq!(actions.len(), 1);
        assert!(matches!(actions[0], Action::Enqueue(Request::Stop)));
        assert!(!state.panel_open);
    }

    /// Stepping Auto speak (cursor up from the first row to the last, then an arrow) is an edit: it
    /// lands in the settings the speaking thread reads and in the file, and it answers one repaint.
    #[test]
    fn an_edit_is_live_in_the_run_and_written_when_the_file_is_open() {
        let mut state = session(Some("edit-written"), "");
        dispatch(
            PanelIn::Key {
                key: "up".into(),
                text: String::new(),
            },
            &mut state,
        );
        let actions = dispatch(
            PanelIn::Key {
                key: "right".into(),
                text: String::new(),
            },
            &mut state,
        );
        assert_eq!(actions.len(), 1);
        assert_eq!(frame_type(&actions[0]), "panel_render");
        assert!(
            !state
                .settings
                .lock()
                .unwrap()
                .auto_speak_projects
                .is_empty(),
            "this project's override is live for the run"
        );
        assert!(
            scratch_path("edit-written").join("settings.json").exists(),
            "the edit reached the file"
        );
    }

    /// A run with no settings directory still honors the edit for itself, and says so in the panel it
    /// redraws.
    #[test]
    fn an_edit_survives_a_run_that_cannot_write() {
        let mut state = session(None, "");
        dispatch(
            PanelIn::Key {
                key: "up".into(),
                text: String::new(),
            },
            &mut state,
        );
        let actions = dispatch(
            PanelIn::Key {
                key: "right".into(),
                text: String::new(),
            },
            &mut state,
        );
        assert_eq!(actions.len(), 1);
        assert_eq!(frame_type(&actions[0]), "panel_render");
        assert!(
            !state
                .settings
                .lock()
                .unwrap()
                .auto_speak_projects
                .is_empty(),
            "the edit is live for this run"
        );
        let sentence = state
            .store
            .sentence()
            .expect("saving is refused, and the run knows it");
        let Action::Frame(frame) = &actions[0] else {
            panic!("expected a repaint")
        };
        let last_line = frame["lines"].as_array().unwrap().last().unwrap();
        assert!(
            last_line.as_str().unwrap().contains(sentence),
            "the repaint carries the fault"
        );
    }

    #[test]
    fn auditioning_the_last_message_uses_the_cache() {
        let mut state = session(Some("audition"), "what the agent last said");
        let actions = dispatch(
            PanelIn::Key {
                key: "rune".into(),
                text: "s".into(),
            },
            &mut state,
        );
        match &actions[1] {
            Action::Enqueue(Request::Play { text, settings }) => {
                assert_eq!(text, "what the agent last said");
                assert_eq!(settings.volume, state.settings.lock().unwrap().volume);
            }
            _ => panic!("expected an audition"),
        }
    }

    /// An empty cache is nothing to audition: the panel goes quiet instead.
    #[test]
    fn an_empty_cache_leaves_the_panel_quiet() {
        let mut state = session(Some("audition-empty"), "");
        let actions = dispatch(
            PanelIn::Key {
                key: "rune".into(),
                text: "s".into(),
            },
            &mut state,
        );
        assert!(matches!(actions[1], Action::Enqueue(Request::Stop)));
    }

    /// Opening answers as a command response carrying a request id, a repaint as a panel_render frame,
    /// and both carry the same body. The harness reads both names, so a change to one is a change to
    /// both, and this unit fails if they drift apart.
    #[test]
    fn the_open_answer_and_the_repaint_carry_the_same_body() {
        let mut state = session(Some("same-body"), "");
        let opened = state.panel.open_response("req-1", None);
        let repainted = state.panel.repaint(None);
        for field in ["title", "lines", "footer"] {
            assert_eq!(
                opened.get("open_panel").and_then(|v| v.get(field)),
                repainted.get(field),
                "{field} must match in both frames"
            );
        }
        assert_eq!(frame_type(&Action::Frame(repainted)), "panel_render");
        assert_eq!(
            opened.get("action").and_then(Value::as_str),
            Some("open_panel")
        );
        assert_eq!(opened.get("id").and_then(Value::as_str), Some("req-1"));
    }

    /// Auto-speak hangs on this gate, so it is worth naming the values out loud. The host's own
    /// name for a finished answer (`end`, what zot puts on the wire) and the provider's name the
    /// docs show (`end_turn`) both have to count; a step that goes on working does not.
    #[test]
    fn only_a_finished_answer_counts_as_one() {
        for stop in ["end", "end_turn", "length", "max_tokens", "some_new_name"] {
            assert!(is_final_stop(stop), "{stop} should read as an answer");
        }
        for stop in ["", "tool_use", "error", "aborted", "cancelled", "refusal"] {
            assert!(!is_final_stop(stop), "{stop} should not speak");
        }
    }

    /// A session can move between projects while a panel is open, and the panel has to move with it:
    /// its arrows edit the project the next answer will be read against. With nothing showing, a
    /// project change is not a frame we owe anybody.
    #[test]
    fn an_event_from_another_project_moves_the_open_panel_with_it() {
        let mut open = session(Some("cwd-open"), "");
        open.project = PathBuf::from("/first");
        let actions = dispatch(event("session_started", Some("/second")), &mut open);
        assert_eq!(
            open.project,
            PathBuf::from("/second"),
            "the scoping follows the event"
        );
        assert_eq!(actions.len(), 1);
        assert_eq!(frame_type(&actions[0]), "panel_render");

        let mut closed = session(Some("cwd-closed"), "");
        closed.panel_open = false;
        assert!(dispatch(event("session_started", Some("/second")), &mut closed).is_empty());
    }

    /// What the agent said is recorded and answered with no frame at all: the cache is for `/tts` and
    /// auto speak to read later.
    #[test]
    fn an_agent_message_records_itself_and_answers_nothing() {
        let mut state = session(Some("record"), "");
        let message =
            decode(r#"{"type":"event","event":"assistant_message","session_id":"sess","text":"the answer"}"#)
                .expect("an event frame");
        assert!(dispatch(message, &mut state).is_empty());
        let cache = state.messages.lock().unwrap();
        assert_eq!(cache.newest, "the answer");
        assert_eq!(cache.for_session("sess"), "the answer");
    }

    /// Typing a message is itself the reason to go quiet, and it needs no note about it: the frame
    /// answers with the one request that cuts an utterance off.
    #[test]
    fn typing_a_message_cuts_off_whatever_is_playing() {
        let mut state = session(Some("prompt-stop"), "");
        let actions = dispatch(event("user_prompt_submit", None), &mut state);
        assert_eq!(actions.len(), 1);
        assert!(matches!(actions[0], Action::Enqueue(Request::Stop)));
    }

    /// Auto speak is the one arm that queues audio with no command behind it, so both gates are named
    /// here: the project has to want it, and the turn has to have finished.
    #[test]
    fn a_finished_turn_speaks_for_a_project_that_asked() {
        let mut state = session(Some("auto-on"), "what the agent last said");
        state.settings.lock().unwrap().auto_speak = true;
        let actions = dispatch(turn_end("end"), &mut state);
        assert_eq!(actions.len(), 1);
        match &actions[0] {
            Action::Enqueue(Request::Play { text, settings }) => {
                assert_eq!(text, "what the agent last said");
                assert_eq!(
                    *settings,
                    *state.settings.lock().unwrap(),
                    "spoken at the settings the run is holding"
                );
            }
            _ => panic!("a finished turn queues one utterance"),
        }
        // A step that asked for a tool and carried on working is not an answer.
        assert!(dispatch(turn_end("tool_use"), &mut state).is_empty());
    }

    /// The other two ways a `turn_end` stays silent: a project that declined, and a session that never
    /// produced a message. Another session's message in the same cache is not this turn's answer.
    #[test]
    fn a_turn_end_is_quiet_when_the_project_declined_or_nothing_was_said() {
        let mut declined = session(Some("auto-declined"), "what the agent last said");
        assert!(
            dispatch(turn_end("end"), &mut declined).is_empty(),
            "auto speak is off by default"
        );

        let mut unsaid = session(Some("auto-unsaid"), "");
        unsaid.settings.lock().unwrap().auto_speak = true;
        assert!(
            dispatch(turn_end("end"), &mut unsaid).is_empty(),
            "nothing recorded is nothing to speak"
        );
    }

    /// `/tts` with no arguments speaks what this process last saw; `/tts <text>` speaks exactly what was
    /// asked for. Both note what they are starting, both ack, and both hand the audio to the speaking
    /// thread instead of speaking it here.
    #[test]
    fn slash_tts_speaks_what_it_was_asked_for() {
        for (args, spoken, src) in [
            ("", "what the agent last said", "last message"),
            ("say this out loud", "say this out loud", "text"),
        ] {
            let mut state = session(Some(&format!("tts-{src}")), "what the agent last said");
            let actions = dispatch(command("tts", args), &mut state);
            assert_eq!(actions.len(), 3, "{args:?} is a note, an ack and a request");
            assert_eq!(frame_type(&actions[0]), "notify");
            assert_eq!(
                frame_string(&actions[0], "message"),
                Some(format!("synthesizing {src}…").as_str())
            );
            assert_eq!(frame_string(&actions[1], "action"), Some("noop"));
            match &actions[2] {
                Action::Enqueue(Request::Play { text, settings }) => {
                    assert_eq!(text, spoken, "{args:?} speaks what it was given");
                    assert_eq!(*settings, Settings::default(), "at the live settings");
                }
                _ => panic!("the audio is a request, not a frame"),
            }
        }
    }

    /// The wording of a `/tts stop` is what the extension believed was happening, and the request goes
    /// out either way: a speaking thread with nothing queued ignores it.
    #[test]
    fn slash_tts_stop_says_what_it_cut_off() {
        let mut quiet = session(Some("tts-stop-quiet"), "");
        let actions = dispatch(command("tts", "stop"), &mut quiet);
        assert_eq!(actions.len(), 2);
        assert_eq!(
            frame_string(&actions[0], "display"),
            Some("nothing playing")
        );
        assert!(matches!(actions[1], Action::Enqueue(Request::Stop)));

        let mut playing = session(Some("tts-stop-playing"), "");
        playing.playing.store(true, Ordering::SeqCst);
        let actions = dispatch(command("tts", "stop"), &mut playing);
        assert_eq!(frame_string(&actions[0], "display"), Some("stopped"));
    }

    /// An empty cache owes one answer and no audio: "there is nothing to speak yet" beats silence, and
    /// a command that spoke nothing owes no ack.
    #[test]
    fn slash_tts_with_nothing_to_speak_says_so() {
        let mut state = session(Some("tts-empty"), "");
        let actions = dispatch(command("tts", ""), &mut state);
        assert_eq!(actions.len(), 1);
        assert_eq!(frame_string(&actions[0], "action"), Some("display"));
        assert_eq!(
            frame_string(&actions[0], "display"),
            Some("nothing to speak yet")
        );
    }

    /// A command this extension does not have is refused by name, so the host can show why its
    /// completion did nothing.
    #[test]
    fn an_unknown_command_is_refused_by_name() {
        let mut state = session(Some("cmd-unknown"), "");
        let actions = dispatch(command("speak", ""), &mut state);
        assert_eq!(actions.len(), 1);
        assert_eq!(frame_type(&actions[0]), "command_response");
        assert_eq!(
            frame_string(&actions[0], "error"),
            Some("unknown command 'speak'")
        );
    }

    /// Opening the panel is the command's own answer: one frame, carrying the request id and the body,
    /// and the state that keeps the next key going to the panel.
    #[test]
    fn slash_tts_settings_answers_with_the_panel_opened() {
        let mut state = session(Some("cmd-open"), "");
        state.panel_open = false;
        let actions = dispatch(command("tts-settings", ""), &mut state);
        assert_eq!(actions.len(), 1);
        assert_eq!(frame_string(&actions[0], "action"), Some("open_panel"));
        assert_eq!(frame_string(&actions[0], "id"), Some("req-1"));
        assert!(state.panel_open, "the command opened the panel");
    }

    /// The handshake is the run's opening answer: the two commands the host may complete, the three
    /// events this extension listens for, and the ready frame that lets it draw its own footer.
    #[test]
    fn the_handshake_names_what_this_extension_offers() {
        let mut state = session(None, "");
        let actions = dispatch(
            Inbound::HelloAck {
                data_dir: None,
                extension_dir: None,
                cwd: None,
            },
            &mut state,
        );
        let types: Vec<&str> = actions.iter().map(frame_type).collect();
        assert_eq!(
            types,
            ["register_command", "register_command", "subscribe", "ready"]
        );
        assert_eq!(frame_string(&actions[0], "name"), Some("tts"));
        assert_eq!(frame_string(&actions[1], "name"), Some("tts-settings"));
        let events: Vec<&str> = frame(&actions[2])
            .get("events")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap())
            .collect();
        assert_eq!(
            events,
            ["assistant_message", "turn_end", "user_prompt_submit"]
        );
    }

    /// The host naming a directory is the first moment a settings file can exist, and the handshake is
    /// where it appears: the store bound, a voice this machine can actually speak chosen, and the
    /// project the run belongs to taken from the host rather than the working directory.
    #[test]
    fn the_handshake_binds_the_file_and_seeds_a_voice_it_can_speak() {
        let dir = scratch("hello-seed");
        let mut state = session(None, "");
        let actions = dispatch(
            Inbound::HelloAck {
                data_dir: Some(dir.display().to_string()),
                extension_dir: None,
                cwd: Some("/other/proj".to_string()),
            },
            &mut state,
        );
        assert_eq!(actions.len(), 4, "the greeting is still four frames");
        assert_eq!(state.project, PathBuf::from("/other/proj"));
        assert_eq!(state.settings.lock().unwrap().voice, "Maeve");
        let saved = fs::read_to_string(dir.join("settings.json"))
            .expect("the seeded voice is written once");
        assert!(saved.contains("Maeve"), "{saved}");
    }

    /// The host asking us to leave is answered once: the acknowledgment, and the two requests that make
    /// the speaking thread quiet before it ends.
    #[test]
    fn the_shutdown_acks_and_asks_for_quiet() {
        let mut state = session(Some("shutdown"), "");
        let actions = dispatch(Inbound::Shutdown, &mut state);
        assert_eq!(frame_type(&actions[0]), "shutdown_ack");
        assert!(matches!(actions[1], Action::Enqueue(Request::Stop)));
        assert!(matches!(actions[2], Action::Enqueue(Request::Exit)));
    }
}
