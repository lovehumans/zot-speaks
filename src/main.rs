//! zot-speaks — speak the last agent message aloud via Gradium Phonon.
//!
//! Protocol (JSON-lines on stdin/stdout), matching zot's extension docs:
//!   hello (extension-initiated) -> hello_ack -> register_command tts + tts-settings
//!     + subscribe assistant_message + turn_end + user_prompt_submit + ready
//!   assistant_message events -> cache that session's latest `text`
//!   turn_end with a final stop reason -> speak the message of the session that ended, in
//!     projects with auto-speak on
//!   user_prompt_submit -> cut off whatever is still playing, without a note: the user has sent a
//!     message, so the talk that answers the one they replaced has nothing left to say
//!   command_invoked `tts [text]` speaks; `tts stop` cuts it off
//!   command_invoked `tts-settings` opens an interactive panel (voice/volume/temperature/auto-speak);
//!     the panel answers for whichever project the session is currently in
//!   panel_key / panel_close / panel_resize drive the panel; settings persist to <data_dir>/settings.json
//!     moving the voice picker's cursor auditions that voice, `s` speaks the last message in it,
//!     and every new request cuts off the audition it supersedes
//!   queued requests are coalesced, so held keys audition only where the cursor lands
//!   the Temperature row's explanation is the one preview spoken on repeat: it goes on while the row
//!     holds the cursor, re-reads the live settings before each repetition, and ends on the next
//!     utterance, a Silence, or a close
//!   shutdown -> stop, shutdown_ack, exit
//!
//! Playback design (one contract, one code path — the sink, `zot_speaks::sink`):
//!   * `stream_with` yields mono f32 PCM chunks, so time-to-first-audio is decoupled from length.
//!   * The sink owns everything that reaches the player. `Sink::open` starts `ffplay` and states the
//!     format (raw s16le mono on stdin, the speed asked of the player through ffmpeg's `atempo`
//!     filter rather than re-timed here); `Sink::write` converts a chunk to s16le and feeds it at the
//!     player's pace; `Sink::finish` drains or kills the player and turns what it said into a
//!     sentence. The level is applied before the sink, in the synthesis chain (`tts::post_chain`), so
//!     the writer is a conversion and not a volume control. What is left here owns the
//!     utterance: what to synthesize, and when a Stop or a superseding request ends it.
//!   * Voice and temperature go through `SpeechOptions`, resolved against the locally-registered
//!     voice catalog, and every utterance is synthesized from its own noise seed (`tts::SeedPlan`;
//!     `ZOT_SPEAKS_SEED` pins the sequence) so a repeated line is a new take, not the same one.
//!     Stop is cooperative: we drop the `SpeechStream` and close the sink's stdin.
//!   * Pacing to real time lives in the sink, so the player never buffers far ahead — low TTFB,
//!     short tail.
//!   * What reaches the model is filtered first (`tts::spoken_text`): fenced code, markdown table
//!     rows and every inline code span are dropped, the last wherever they sit — alone or inside a pair
//!     of parentheses — so nothing that only appears in code is ever pronounced (ADR-0039), except a span
//!     holding nothing but a term in the glossary, and the lingo in that glossary is handed over as the
//!     phrase a voice can pronounce (ADR-0053). A heading keeps its words with a full stop added after
//!     them. The filter runs in
//!     `zot_speaks::queue`, on the way to `play_one`, which every utterance passes through — an
//!     auto-spoken answer, a `/tts`, a panel audition.

mod panel;
mod wire;

use std::collections::HashMap;
use std::io::{self, BufRead};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use ptts::synth::Synth;
use serde_json::json;

use zot_speaks::queue::{self, Outcome, Request, Utterance};
use zot_speaks::settings::{self, Settings};
use zot_speaks::sink::Sink;
use zot_speaks::tts;
use zot_speaks::voices::{self, VoiceInfo};

use panel::SettingsPanel;
use wire::{Action, Inbound, Out};

const NAME: &str = "zot-speaks";
/// One version per artifact: the package version in `Cargo.toml`, which `dev/test.sh` checks
/// against the version in `extension.json` before it accepts the hello frame.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The agent messages the host has sent. `assistant_message` and `turn_end` both name the
/// `session_id` they belong to, and auto-speak answers for a project, not for a session — so with
/// two sessions in one project a shared cache would read out whichever message arrived last, no
/// matter whose turn ended. `newest` is kept apart because `/tts` and the panel's `s` are the user
/// asking for what they last saw, whichever session wrote it.
#[derive(Default)]
struct Messages {
    newest: String,
    by_session: HashMap<String, String>,
}

impl Messages {
    fn record(&mut self, session: &str, text: &str) {
        self.newest = text.to_string();
        self.by_session
            .insert(session.to_string(), text.to_string());
    }

    /// What the session that just ended last said. A host that omits `session_id` (the field is
    /// optional in the protocol) puts both frames in the same `""` slot and behaves as one session.
    fn for_session(&self, session: &str) -> &str {
        self.by_session
            .get(session)
            .map(String::as_str)
            .unwrap_or("")
    }
}

/// The state a decoded frame is decided against. The panel, the settings store and the project path
/// move into it because the protocol seam mutates all three; the settings value, the message cache, the
/// playing flag and the list of voices this machine can speak are handles to values the speaking thread
/// and the frame answers read, so one edit is heard by all of them.
struct Session {
    panel: SettingsPanel,
    panel_open: bool,
    store: settings::SettingsStore,
    settings: Arc<Mutex<Settings>>,
    messages: Arc<Mutex<Messages>>,
    /// The project the session is running in, from `hello_ack.cwd` and refreshed by every event frame.
    /// Auto speak is scoped per project, so this is what its answer is looked up against.
    project: PathBuf,
    /// What the speaking thread believes it is doing, read by `/tts stop` to say what it cut off.
    playing: Arc<AtomicBool>,
    /// The voices whose reference audio is on this machine, in catalog order. The handshake seeds the
    /// voice setting with the first of them; the panel and `/tts` work from the settings, not this list.
    available: Vec<VoiceInfo>,
}

/// Perform what a decision returned: write the frames, queue the requests. The only place the run loop
/// writes on a decision's behalf, and the only place that knows whether a request reached the speaking
/// thread.
fn apply(out: &Out, tx: &Sender<Request>, actions: Vec<Action>) {
    for action in actions {
        match action {
            Action::Frame(frame) => out.send(&frame),
            Action::Enqueue(request) => {
                if tx.send(request).is_err() {
                    // The speaking thread is gone: its model never loaded, or an earlier `Exit` closed
                    // the queue. Every request goes through this one door, so one note here covers
                    // `/tts`, a panel audition and auto speak alike.
                    out.notify("error", "playback unavailable (model failed to load)");
                }
            }
        }
    }
}

fn main() {
    let out = Out::new();
    let messages = Arc::new(Mutex::new(Messages::default()));
    let playing = Arc::new(AtomicBool::new(false));

    // The environment is read once, here, and the inference pool is sized here too. This is the last
    // moment when no other thread of ours exists, and `xn` fixes its pool width at the first request
    // (ADR-0016, `tts::LoadPlan`).
    let plan = tts::LoadPlan::from_env();
    plan.apply_inference_pool();

    // Only voices this model can speak are offered or registered. The full language-filtered
    // catalog (available and not) drives the picker; registration picks out the local ones.
    let catalog = voices::catalog(&plan.hub, tts::MODEL_LANGUAGE);
    let available: Vec<VoiceInfo> = catalog.iter().filter(|v| v.available).cloned().collect();

    let settings = Arc::new(Mutex::new(Settings::default()));

    let (tx, rx): (Sender<Request>, Receiver<Request>) = mpsc::channel();
    let mut player = {
        let out = out.clone();
        let playing = playing.clone();
        let catalog = catalog.clone();
        let current = settings.clone();
        Some(thread::spawn(move || {
            playback_thread(out, playing, current, rx, catalog, plan)
        }))
    };

    // The one door to `settings.json`: built before the handshake names a directory, bound by that
    // frame, and holding whether settings are being read and written normally. It owns no value and
    // no lock — the settings themselves stay in the `Arc` above.
    let mut session = Session {
        panel: SettingsPanel::new(catalog.clone()),
        panel_open: false,
        store: settings::SettingsStore::new(),
        settings: settings.clone(),
        messages: messages.clone(),
        project: PathBuf::from("."),
        playing: playing.clone(),
        available,
    };

    out.send(&json!({
        "type": "hello",
        "name": NAME,
        "version": VERSION,
        // `panel_resize` is the opt-in the host needs before it reports the column count it wraps
        // panel body lines at (see `SettingsPanel::set_width`).
        "capabilities": ["commands", "events", "panels", "panel_resize"],
    }));

    let stdin = io::stdin();
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(line) => line,
            Err(_) => break,
        };
        // What a line means is decided by the protocol seam, the skip included: a line that is not
        // JSON, a frame type nobody here handles, and a panel frame belonging to another panel all
        // answer `None`.
        let frame = match wire::decode(&line) {
            Some(frame) => frame,
            None => continue,
        };
        // Every frame is decided by the protocol seam, the skip above included. What a decision returns
        // is written and queued here, and nowhere else. `join_player` stays here because the player is
        // this loop's to wait for.
        let shutting_down = matches!(frame, Inbound::Shutdown);
        apply(&out, &tx, wire::dispatch(frame, &mut session));
        if shutting_down {
            join_player(&mut player);
            return;
        }
    }

    // stdin closed without an explicit shutdown: still end playback cleanly.
    let _ = tx.send(Request::Exit);
    join_player(&mut player);
}

fn join_player(player: &mut Option<JoinHandle<()>>) {
    if let Some(handle) = player.take() {
        // The playback thread reaps its sink child before returning, so joining here
        // guarantees no orphaned sink process on exit.
        let _ = handle.join();
    }
}

/// What the extension log keeps about a settings fault (`logs/ext-zot-speaks.log`, where the host
/// writes what we print to stderr). The panel shows the sentence the settings module wrote; the
/// detail too long for that row lives here, prefixed with the extension's name like every other line.
fn log_settings_fault(fault: &settings::SettingsFault) {
    match fault {
        settings::SettingsFault::Unreadable(reason) => {
            eprintln!("zot-speaks: settings are not readable ({reason}); using defaults");
        }
        settings::SettingsFault::Unsaveable(reason) => {
            eprintln!("zot-speaks: could not save settings: {reason}");
        }
        settings::SettingsFault::NoDirectory => {
            eprintln!(
                "zot-speaks: the host named no settings directory; settings will not persist"
            );
        }
    }
}

/// Own the `Synth` on a dedicated thread: load it once (in the background, while the protocol is
/// already live), then speak what the queue asks for. A request enqueued during warmup sits in the
/// channel until the loop starts reading it.
fn playback_thread(
    out: Arc<Out>,
    playing: Arc<AtomicBool>,
    current: Arc<Mutex<Settings>>,
    rx: Receiver<Request>,
    catalog: Vec<VoiceInfo>,
    plan: tts::LoadPlan,
) {
    out.notify("info", "loading Phonon model…");
    let synth = match tts::load_synth(&catalog, &plan) {
        Ok(synth) => synth,
        Err(e) => {
            out.notify("error", &format!("model load failed: {e}"));
            return; // /tts will report playback unavailable
        }
    };
    out.notify("info", &format!("ready ({} Hz).", synth.sample_rate()));

    // What to speak next is the library's decision (ADR-0047). What speaking one utterance means is
    // ours, and `play_one` reads the same queue the loop drains. One noise seed per utterance,
    // drawn as the utterance starts, from the base the plan read out of `ZOT_SPEAKS_SEED` or drew
    // from the clock: with ptts' own default the same sentence would come back as the identical take
    // every time it is spoken.
    queue::speak_queue(&rx, &current, &mut |utterance| {
        play_one(&synth, &plan.seeds, &out, &playing, &rx, utterance)
    });
}

/// Synthesize + stream one utterance, watching for a cooperative Stop or a superseding request
/// between PCM chunks. `seeds` is asked for one seed per utterance, which is what makes a repeated
/// line a new take rather than the same one replayed. The text arrives already filtered, by the queue
/// that decided this line was worth speaking (`queue::utterance_for`), and a request this control
/// point takes out of the queue is reported back as `Outcome::Next`: the loop is what speaks it next.
fn play_one(
    synth: &Synth,
    seeds: &tts::SeedPlan,
    out: &Arc<Out>,
    playing: &AtomicBool,
    rx: &Receiver<Request>,
    utterance: &Utterance,
) -> Outcome {
    let (spoken, settings) = match utterance {
        Utterance::Play { spoken, settings } | Utterance::Loop { spoken, settings } => {
            (spoken, settings)
        }
    };
    let (options, used_voice) = tts::build_options(synth, settings, seeds.next());
    if !settings.voice.is_empty() && used_voice.is_none() {
        out.notify(
            "warn",
            &format!(
                "voice '{}' is not registered locally; using default",
                settings.voice
            ),
        );
    }
    let mut stream = match synth.stream_with(spoken, &options) {
        Ok(stream) => stream,
        Err(e) => {
            out.notify("error", &format!("synthesis failed: {e}"));
            return Outcome::Quiet;
        }
    };
    let rate = stream.sample_rate();
    // Start the player. Spawn is part of streaming, not a preflight: the pipe exists while the model
    // is still working, so sound starts at the first chunk. A player that starts and then dies is not
    // a spawn failure — it is reported where it actually shows up, at the teardown.
    let speed = settings.speed;
    let mut sink = match Sink::open(rate, speed) {
        Ok(sink) => sink,
        Err(e) => {
            // "Not installed", "present but not startable" and "no stdin" are three different
            // sentences and Sink names them; only the first is an install hint.
            out.notify("error", &e.report());
            return Outcome::Quiet;
        }
    };

    // Announced only now that the player is actually running: a request that could not be played is
    // not announced as if it were. The player is not named — there is one, and it earns a mention
    // only when it fails.
    out.notify(
        "info",
        &format!(
            "speaking as {} at temp {:.2}, vol {:.0}%, speed {}",
            used_voice.clone().unwrap_or_else(|| "default".to_string()),
            options.temperature.unwrap_or(0.0),
            settings.volume * 100.0,
            speed.label(),
        ),
    );

    playing.store(true, Ordering::SeqCst);
    // An utterance that reaches the end of its stream has finished; that is what a repeat waits for.
    // A Stop, a player that gave up, or a line with no audio in it reports `Quiet` instead.
    let mut outcome = Outcome::Finished;
    // Audio the user has moved on from: drives the bounded grace at the teardown below.
    let mut cut_short = false;

    for chunk in stream.by_ref() {
        match chunk {
            Ok(samples) => {
                // `write` is the whole feed: encode, hand over, and wait out the share of real time
                // the chunk represents, so the sink buffer stays small. That pacing is what makes
                // both TTFB low and the stop tail short.
                if sink.write(&samples).is_err() {
                    break; // sink vanished (the player died); stop cleanly
                }
            }
            Err(e) => {
                out.notify("error", &format!("stream error: {e}"));
                break;
            }
        }

        // Cooperative control point: between chunks, honor Stop / new Play / new Loop / Exit.
        match rx.try_recv() {
            Ok(Request::Stop) => {
                outcome = Outcome::Quiet;
                cut_short = true;
                break;
            }
            Ok(request @ (Request::Play { .. } | Request::Loop { .. })) => {
                // The panel wants this line said on repeat. Cutting this utterance short is right
                // even when it is that very line playing: the panel only asks for a repeat when it
                // has stopped asking, so what follows is the same sentence at a new value. The
                // request is reported back, because the loop is what speaks it next.
                outcome = Outcome::Next(request);
                cut_short = true;
                break;
            }
            Ok(Request::Exit) => {
                outcome = Outcome::Next(Request::Exit);
                break;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                outcome = Outcome::Next(Request::Exit);
                break;
            }
        }
    }

    playing.store(false, Ordering::SeqCst);
    drop(stream); // SpeechStream::drop halts generation workers.

    // The teardown is the sink's: close the pipe, wait for the player or kill it, and find out what
    // it has to say about how its run ended. A player that gave up is not worth repeating after.
    let finished = sink.finish(cut_short);
    if let Some(reason) = finished.failure() {
        out.notify("error", reason);
    }
    // A player that gave up is not worth repeating after, and neither is a line that produced no
    // audio at all; otherwise a broken player would make an explanation retry forever. An `Exit` the
    // control point took is the one report this teardown may not overrule, because the loop has to
    // hear about it before it goes back to waiting for a request that will never arrive.
    let exiting = matches!(outcome, Outcome::Next(Request::Exit));
    if !exiting && (finished.failure().is_some() || finished.silent()) {
        outcome = Outcome::Quiet;
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::Messages;

    /// One process serves every session of a project, so the cache has to know whose message is
    /// whose: a `turn_end` may only read out what *that* session last said.
    #[test]
    fn a_session_only_ever_hears_its_own_message() {
        let mut m = Messages::default();
        m.record("sess-a", "written while the user was elsewhere");
        m.record("sess-b", "this turn's answer");
        assert_eq!(
            m.for_session("sess-a"),
            "written while the user was elsewhere"
        );
        assert_eq!(m.for_session("sess-b"), "this turn's answer");
        // A session that never produced a message has nothing to read out, even though another
        // session's message sits in the same cache. This is the bug: speaking it would pass.
        assert_eq!(m.for_session("sess-c"), "");
    }

    /// A session's slot holds its latest message, and `/tts` reads the newest one seen whatever
    /// wrote it.
    #[test]
    fn a_session_keeps_its_latest_and_the_process_keeps_the_newest() {
        let mut m = Messages::default();
        m.record("sess-a", "first");
        m.record("sess-a", "second");
        m.record("sess-b", "third");
        assert_eq!(
            m.for_session("sess-a"),
            "second",
            "a slot holds its latest message"
        );
        assert_eq!(m.newest, "third", "/tts reads what was last written");
    }
}
