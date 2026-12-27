//! What reaches the phonemizer, before and after `zot_speaks::tts::spoken_text`.
//!
//! Run it with `cargo run --release --example spoken_text_probe`. It loads no model: both columns are
//! pure text, `ptts`' own normalization applied to the message as written and to what this extension
//! hands it. It is the probe behind the claims in `docs/` and `CHANGELOG.md` about what a voice cannot
//! read, and it is why the filter drops fences, tables and glossed code rather than braces (which
//! `ptts` already drops).
use ptts::preprocess::{Lang, Rules, normalize_text};
use zot_speaks::tts::spoken_text;

fn main() {
    let cases = [
        // The house shape (ADR-0039): the words carry the sentence, the exact form is for the eye.
        "Run the formatter over all targets with the provided command `cargo fmt --all -- --check`.",
        "The GitHub command line tool (`gh`) bullet carries the reading.",
        "The working notes (`AGENTS.md`) carry the reading, and the words are the subject.",
        "The harness (`dev/test.sh`) and the sink test (`dev/test-sink.sh`) cover it.",
        "The tag is version one ten one (`v1.10.1`).",
        "```rust\nlet x = foo(bar);\n```\nDone.",
        "| card | state |\n|---|---|\n| v1.10.1 | done |\nThree cards are in ready.",
        "**bold** and # heading and - bullet and [link](docs/DESIGN.md)",
        "## The gates\n### One commit carries the change\nAll green.",
        "## Run the formatter (`cargo fmt`)\nA heading whose words end in a parenthesized name.",
        "## Is it fast?\n## Listen:\n## Stop!\nQuiet.",
        // A blockquote marker: `ptts` hands it to the tokenizer as written, so the filter replaces it
        // with the word Quote, once per run of quoted lines.
        "> The owner wrote this, and I am quoting it.\nBack to my own words.",
        // The glossary (ADR-0053): `ptts` hands a stream's name to the tokenizer as the agent wrote it,
        // so the filter says the phrase a voice can pronounce, and keeps the stop that closed the term.
        "Today it goes to stderr in three sentences, and stdout carries the answer.",
        // A span holding nothing but a term is the exception to the span rule (ADR-0053 as the owner
        // amended it the same day). A line that already says the phrase does not say it twice.
        "Run `stderr` now: the name written for the eye is spoken.",
        "standard error (`stderr`) is one phrase, and stderr-only is one word.",
        // The case behind the skill's number rule: a figure with grouping spaces reaches the model as
        // digit groups, the same digits without them as a number, and a colon clock unchanged.
        "Checked at 16:52:06: 7 458 792 bytes, or 7458792, about 7.4 MB.",
        // A span is silent wherever it sits, so a figure that has to be heard is written as words and
        // the exact digits stay for the eye.
        "The manifest is about seven megabytes (`7458792`).",
        // The two examples `ptts` 0.8.0 gives for the character pass now covering en. Run on 0.7.1 and
        // 0.8.0, these are the before and after of that change (upstream pull request 366).
        "The release covers 2024–25 and the previous one 2023–24.",
        "It costs $ 5 for one seat, $5 for a student, and 5 dollars for a school.",
        // The limit of that range rule, measured on both versions: the dash is only read as a range
        // when both of its ends are plain digits, so the speed range written with an x on each end
        // keeps losing its dash.
        "Set the speed to 0.5x–2.0x.",
        // The other dash a writer reaches for, which this rule never covers: an em dash is dropped even
        // when both ends are plain digits, so the same year range written with one loses the reading.
        "The release covers 2024—25.",
        // The readings `ptts` 0.10.1 added (upstream pull requests 482 and 487): dates, times, ratios,
        // versions, issue numbers, dash codes and long digit runs. Run on 0.8.0 and 0.10.1, these are
        // the before and after of that change.
        "The snapshot dates from 2026-12-01.",
        "The meeting is at 9:00 am and the log stops at 18:00.",
        "The screen is 16:9.",
        "The library is v2.4.",
        "See #15 for the fix.",
        "Order INV-00928 has id 48213907.",
        "It takes 3-5 days.",
        // Two hyphens typed as a dash are dropped like an em dash on 0.10.1 (upstream pull request
        // 489); on 0.8.0 they reached the model as written.
        "Wait -- then go.",
        // A trailing `;` or `:` is dropped on 0.10.1, so the text ends on its last word (the 0.8.3
        // fix, upstream pull request 432); on 0.8.0 the trailing one arrived as a comma.
        "The list ends here; the note ends here:",
    ];
    for case in cases {
        let spoken = spoken_text(case);
        println!(
            "written   : {}\nbefore    : {}\nafter     : {}\n",
            case.replace('\n', "\\n"),
            normalize_text(case, Lang::En, Rules::DEFAULT),
            normalize_text(&spoken, Lang::En, Rules::DEFAULT)
        );
    }
}
