//! Terminal output and the permission prompt.
//!
//! # The permission prompt is the product's safety boundary
//!
//! Everything else in this file is cosmetics. The prompt is not. Two rules it
//! must never break:
//!
//! 1. **Show the literal thing being approved.** The exact command string, the
//!    exact diff. Never a summary. A user approving `rm -rf build/` has to see
//!    that text, because the whole point is that they can catch a mistake the
//!    model is about to make.
//! 2. **Anything that is not a clear yes is a no.** End of input, an
//!    unreadable terminal, a stray keystroke — all deny. There is no
//!    "probably fine" branch, and the default on bare Enter is deny.
//!
//! Colour is written only when stdout is a terminal, so piping to a file or
//! another program produces clean text rather than escape codes.

use std::io::{IsTerminal, Write};

use taocode_core::permission::{Decision, PermissionRequest};

pub struct Style {
    colour: bool,
}

impl Style {
    pub fn detect() -> Self {
        // Honour NO_COLOR, which is the de facto standard, and skip colour
        // when output is redirected.
        let no_color = std::env::var_os("NO_COLOR").is_some();
        Self {
            colour: std::io::stdout().is_terminal() && !no_color,
        }
    }

    /// Colour-free style. Used by tests, which assert on exact strings.
    #[cfg(test)]
    pub fn plain() -> Self {
        Self { colour: false }
    }

    fn wrap(&self, code: &str, text: &str) -> String {
        if self.colour {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    pub fn dim(&self, t: &str) -> String {
        self.wrap("2", t)
    }
    pub fn bold(&self, t: &str) -> String {
        self.wrap("1", t)
    }
    pub fn red(&self, t: &str) -> String {
        self.wrap("31", t)
    }
    pub fn green(&self, t: &str) -> String {
        self.wrap("32", t)
    }
    pub fn yellow(&self, t: &str) -> String {
        self.wrap("33", t)
    }
    pub fn cyan(&self, t: &str) -> String {
        self.wrap("36", t)
    }

    /// Colour a diff line by its leading marker.
    pub fn diff_line(&self, line: &str) -> String {
        if line.starts_with('+') {
            self.green(line)
        } else if line.starts_with('-') {
            self.red(line)
        } else if line.starts_with("---") || line.starts_with("+++") {
            self.dim(line)
        } else {
            line.to_string()
        }
    }
}

/// Asks the user on stdin. Denies on anything that is not an explicit yes.
pub struct TerminalApprover {
    style: Style,
    /// Set when the terminal cannot be read, so the reason is explained once
    /// rather than on every call.
    explained_non_interactive: bool,
}

impl TerminalApprover {
    pub fn new(style: Style) -> Self {
        Self {
            style,
            explained_non_interactive: false,
        }
    }
}

impl taocode_core::agent::Approver for TerminalApprover {
    fn ask(&mut self, request: &PermissionRequest) -> Decision {
        let s = &self.style;

        println!();
        println!(
            "{} {}",
            s.yellow("‣ permission needed:"),
            s.bold(&request.summary)
        );

        // Rule 1: the literal thing, never a paraphrase.
        if let Some(detail) = &request.detail {
            println!();
            for line in detail.lines() {
                println!("  {}", s.diff_line(line));
            }
        }
        println!();

        // Rule 2: if the terminal cannot be read, that is a no.
        if !std::io::stdin().is_terminal() {
            if !self.explained_non_interactive {
                eprintln!(
                    "{}",
                    s.red(
                        "  denied: stdin is not a terminal, so there is nobody to ask. \
                         Run interactively, or pass --dangerously-skip-permissions if you \
                         have read what this will do."
                    )
                );
                self.explained_non_interactive = true;
            }
            return Decision::Deny;
        }

        print!(
            "  {} [{}es / {}o / {}lways allow this exact thing] ",
            s.bold("allow?"),
            s.green("y"),
            s.red("N"),
            s.cyan("a")
        );
        let _ = std::io::stdout().flush();

        let mut line = String::new();
        match std::io::stdin().read_line(&mut line) {
            // End of input is not consent.
            Ok(0) | Err(_) => Decision::Deny,
            Ok(_) => match line.trim().to_ascii_lowercase().as_str() {
                "y" | "yes" => Decision::Allow,
                "a" | "always" => Decision::AllowAlways,
                // Bare Enter, "n", or anything unrecognised.
                _ => Decision::Deny,
            },
        }
    }
}

/// Render the agent's event stream to the terminal.
pub struct Renderer {
    pub style: Style,
    /// Whether reasoning (chain-of-thought) is shown.
    pub show_reasoning: bool,
    /// True once any assistant text has been printed this turn, so a newline
    /// is only emitted when there is something to terminate.
    mid_text: bool,
}

impl Renderer {
    pub fn new(style: Style, show_reasoning: bool) -> Self {
        Self {
            style,
            show_reasoning,
            mid_text: false,
        }
    }

    pub fn handle(&mut self, event: &taocode_core::AgentEvent) {
        use taocode_core::AgentEvent as E;
        // Each arm finishes any in-progress streamed line *before* borrowing
        // `self.style`, so the mutable and immutable borrows never overlap.
        match event {
            E::TurnStarted { .. } | E::ToolAutoApproved { .. } | E::CostUpdate { .. } => {}
            E::ReasoningDelta(r) => {
                if self.show_reasoning {
                    print!("{}", self.style.dim(r));
                    let _ = std::io::stdout().flush();
                }
            }
            E::Text(t) => {
                // Streamed in fragments, so print without a newline and let
                // the model's own formatting come through.
                print!("{t}");
                let _ = std::io::stdout().flush();
                self.mid_text = true;
            }
            E::ToolStarted { name, summary, .. } => {
                self.end_text();
                let label = self.style.dim(&format!("[{name}]"));
                println!("  {label} {}", self.style.dim(summary));
            }
            E::ToolDenied { summary, .. } => {
                self.end_text();
                println!("  {} {summary}", self.style.red("denied:"));
            }
            E::ToolFinished {
                name,
                output,
                is_error,
                ..
            } => {
                if *is_error {
                    self.end_text();
                    let first = output.lines().next().unwrap_or("").trim().to_string();
                    let label = self.style.red(&format!("[{name}] error:"));
                    println!("  {label} {first}");
                }
            }
            E::Finished { reason } => {
                let reason = *reason;
                self.end_text();
                self.report_stop(reason);
            }
        }
    }

    fn end_text(&mut self) {
        if self.mid_text {
            println!();
            self.mid_text = false;
        }
    }

    /// Say why the loop stopped, when it stopped for a reason the user needs
    /// to act on. A normal completion says nothing.
    fn report_stop(&self, reason: taocode_core::StopReason) {
        use taocode_core::StopReason as R;
        let s = &self.style;
        match reason {
            R::Completed => {}
            R::SpendCap => println!(
                "\n{}",
                s.yellow(
                    "Stopped: session spend cap reached. Raise it with --cap, or start a \
                     new session."
                )
            ),
            R::TurnLimit => println!(
                "\n{}",
                s.yellow(
                    "Stopped: hit the maximum number of steps without finishing. Try a \
                     narrower request."
                )
            ),
            R::RepeatedItself => println!(
                "\n{}",
                s.yellow(
                    "Stopped: the model kept repeating the same tool call. Try rephrasing, \
                     or a different model with --model."
                )
            ),
            R::Denied => println!(
                "\n{}",
                s.yellow("Stopped: permission was refused and the model had nothing else to try.")
            ),
        }
    }

    /// One-line cost summary.
    pub fn cost_summary(&self, cost: &taocode_core::CostTracker) -> String {
        let s = &self.style;
        let cap = match cost.cap_usd() {
            Some(c) => format!(" of ${c:.2}"),
            None => " (uncapped)".to_string(),
        };
        // Token counts are shown, not just dollars, because the dollar
        // figure alone cannot tell you *why* a session is expensive. The
        // commonest cause is a large tool surface: every MCP server's schemas
        // sit in the prompt of every request whether the model uses them or
        // not, and without the input count there is no way to notice.
        let mut line = format!(
            "${:.4}{cap} · {} requests · {} in / {} out · {:.0}% of input served from cache",
            cost.spent_usd(),
            cost.requests(),
            thousands(cost.prompt_tokens()),
            thousands(cost.completion_tokens()),
            cost.cache_hit_rate() * 100.0,
        );
        if cost.requests() > 0 {
            line.push_str(&format!(
                " · {} input tokens per request",
                thousands(cost.prompt_tokens() / u64::from(cost.requests()))
            ));
        }
        s.dim(&line)
    }
}

/// Digit grouping, so a five-figure token count is readable at a glance.
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_counts_are_grouped_for_reading() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(42), "42");
        assert_eq!(thousands(1_234), "1,234");
        assert_eq!(thousands(8_816), "8,816");
        assert_eq!(thousands(1_234_567), "1,234,567");
    }

    #[test]
    fn the_cost_line_reports_input_size_so_a_large_tool_surface_is_visible() {
        // A session can be expensive purely because of how many tool schemas
        // are in the prompt. Dollars alone do not reveal that.
        let mut cost = taocode_core::CostTracker::with_cap(Some(5.0));
        cost.record(
            &taocode_core::wire::Usage {
                prompt_tokens: 8_816,
                completion_tokens: 12,
                total_tokens: 8_828,
                prompt_tokens_details: taocode_core::wire::PromptDetails { cached_tokens: 0 },
            },
            &taocode_core::Price {
                input_per_mtok: 1.225,
                cache_read_per_mtok: 0.245,
                output_per_mtok: 3.85,
            },
        );
        let line = Renderer::new(Style::plain(), false).cost_summary(&cost);
        assert!(line.contains("8,816 in"), "{line}");
        assert!(line.contains("8,816 input tokens per request"), "{line}");
    }

    #[test]
    fn plain_style_emits_no_escape_codes() {
        // Piping to a file must produce clean text.
        let s = Style::plain();
        assert_eq!(s.red("danger"), "danger");
        assert_eq!(s.bold("x"), "x");
        assert!(!s.diff_line("+ added").contains('\x1b'));
    }

    #[test]
    fn colour_style_wraps_and_resets() {
        let s = Style { colour: true };
        let out = s.green("ok");
        assert!(out.starts_with("\x1b[32m"));
        assert!(out.ends_with("\x1b[0m"));
    }

    #[test]
    fn diff_lines_are_coloured_by_marker() {
        let s = Style { colour: true };
        assert!(s.diff_line("+ new").contains("32m"), "additions green");
        assert!(s.diff_line("- old").contains("31m"), "removals red");
    }

    #[test]
    fn cost_summary_shows_spend_cap_and_cache_rate() {
        let r = Renderer::new(Style::plain(), false);
        let cost = taocode_core::CostTracker::with_cap(Some(5.0));
        let out = r.cost_summary(&cost);
        assert!(out.contains("$0.0000"), "{out}");
        assert!(out.contains("of $5.00"), "{out}");
        assert!(out.contains("cache"), "{out}");
    }

    #[test]
    fn cost_summary_says_uncapped_rather_than_implying_a_limit() {
        let r = Renderer::new(Style::plain(), false);
        let out = r.cost_summary(&taocode_core::CostTracker::with_cap(None));
        assert!(out.contains("uncapped"), "{out}");
    }

    #[test]
    fn stop_reasons_other_than_completion_are_explained() {
        // A user who hits a cap or a turn limit needs to know what to do; a
        // normal completion needs no commentary.
        use taocode_core::StopReason as R;
        for reason in [R::SpendCap, R::TurnLimit, R::RepeatedItself, R::Denied] {
            // Exercised for panics and for the absence of a silent branch.
            Renderer::new(Style::plain(), false).report_stop(reason);
        }
        Renderer::new(Style::plain(), false).report_stop(R::Completed);
    }
}

impl Renderer {
    /// One line saying what the turn actually did.
    ///
    /// Printed next to the model's own account of itself, which cannot be
    /// checked against itself. Returns `None` for a turn that neither changed
    /// a file nor ran a command **and** said nothing worth doubting — that is
    /// never the case here, so it always prints: the empty result is the most
    /// useful one, because a long confident reply that touched nothing is the
    /// shape of a model describing work rather than doing it.
    pub fn effects_summary(&self, e: &taocode_core::agent::Effects) -> String {
        let s = &self.style;
        if e.is_empty() {
            return s.dim("nothing on disk changed, no command ran");
        }

        let mut parts = Vec::new();
        if !e.files.is_empty() {
            parts.push(format!(
                "{} {} changed: {}",
                e.files.len(),
                if e.files.len() == 1 { "file" } else { "files" },
                e.files.join(", ")
            ));
        } else if !e.commands.is_empty() {
            // Not "nothing changed": a command can write anything, and saying
            // nothing changed would be a claim this cannot support.
            parts.push("no file edited directly".to_string());
        }
        if !e.commands.is_empty() {
            parts.push(format!(
                "{} {} run: {}",
                e.commands.len(),
                if e.commands.len() == 1 {
                    "command"
                } else {
                    "commands"
                },
                e.commands
                    .iter()
                    .map(|c| one_line(c))
                    .collect::<Vec<_>>()
                    .join(" ; ")
            ));
        }
        let line = s.dim(&parts.join(" · "));
        if e.commands.is_empty() {
            return line;
        }
        // Commands are opaque. A shell can write a file, and that write does
        // not pass through the file tools, so it never reaches `files`.
        // Observed: a run reported two files changed while git showed three,
        // because the third was rewritten by a python heredoc inside bash. A
        // summary whose whole purpose is to be trusted must not overstate
        // what it actually knows.
        format!(
            "{line}\n{}",
            s.dim("file list covers the file tools only; commands may have changed more")
        )
    }
}

/// Flattens a command to one line, shortened.
///
/// A summary is only useful if it is one line. A heredoc or a `python3 -c`
/// with embedded newlines otherwise spills across the terminal and buries the
/// file list it sits next to.
fn one_line(cmd: &str) -> String {
    const MAX: usize = 60;
    let flat = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > MAX {
        let mut out: String = flat.chars().take(MAX - 1).collect();
        out.push('…');
        out
    } else {
        flat
    }
}

#[cfg(test)]
mod effects_summary_tests {
    use super::*;
    use taocode_core::agent::Effects;

    fn plain() -> Renderer {
        Renderer::new(Style::plain(), false)
    }

    #[test]
    fn a_turn_that_changed_nothing_says_so() {
        let out = plain().effects_summary(&Effects::default());
        assert!(out.contains("nothing on disk changed"), "{out}");
    }

    #[test]
    fn files_and_commands_are_both_named() {
        let e = Effects {
            files: vec!["src/a.rs".into(), "notes.md".into()],
            commands: vec!["cargo test".into()],
        };
        let out = plain().effects_summary(&e);
        assert!(out.contains("2 files changed: src/a.rs, notes.md"), "{out}");
        assert!(out.contains("1 command run: cargo test"), "{out}");
    }

    #[test]
    fn a_turn_that_ran_commands_does_not_claim_the_file_list_is_complete() {
        // A real run reported "2 files changed" while git showed three: the
        // third was rewritten by a python heredoc inside bash, which never
        // touches the file tools and so never reaches `files`.
        let e = Effects {
            files: vec!["a.txt".into()],
            commands: vec!["python3 -c \"open('b.txt','w').write('x')\"".into()],
        };
        let out = plain().effects_summary(&e);
        assert!(out.contains("commands may have changed more"), "{out}");
    }

    #[test]
    fn a_turn_with_no_commands_makes_no_excuses() {
        // Without a shell in the turn, the file list really is complete, and
        // hedging there would train people to ignore the caveat.
        let e = Effects {
            files: vec!["a.txt".into()],
            commands: Vec::new(),
        };
        let out = plain().effects_summary(&e);
        assert!(!out.contains("may have changed more"), "{out}");
    }

    #[test]
    fn commands_with_no_file_edits_do_not_claim_nothing_changed() {
        // "nothing changed" would be a claim this cannot support: the command
        // may have written anything.
        let e = Effects {
            files: Vec::new(),
            commands: vec!["sh deploy.sh".into()],
        };
        let out = plain().effects_summary(&e);
        assert!(out.contains("no file edited directly"), "{out}");
        assert!(!out.contains("nothing on disk changed"), "{out}");
    }

    #[test]
    fn a_multi_line_command_is_flattened_and_shortened() {
        // A `python3 -c "..."` or a heredoc otherwise spills across the
        // terminal and buries the file list beside it.
        let e = Effects {
            files: Vec::new(),
            commands: vec!["python3 -c \"\nimport x\nassert x.f() == 1\nprint('ok')\n\"".into()],
        };
        let out = plain().effects_summary(&e);
        // The caveat about commands is its own line. What must not wrap is
        // the command itself, which is the first line.
        let first = out.lines().next().unwrap();
        assert!(first.contains("python3 -c"), "{first}");
        // Flattened, not truncated: the newlines became spaces, which is
        // what keeps the command on one line beside the file list.
        assert!(
            first.contains("import x assert x.f() == 1"),
            "should be flattened onto one line: {first:?}"
        );
    }

    #[test]
    fn a_very_long_command_is_truncated() {
        let e = Effects {
            files: Vec::new(),
            commands: vec!["echo ".to_string() + &"x".repeat(300)],
        };
        let out = plain().effects_summary(&e);
        let first = out.lines().next().unwrap();
        assert!(first.contains('…'), "{first}");
        assert!(first.chars().count() < 120, "{}", first.chars().count());
    }

    #[test]
    fn one_file_is_singular() {
        let e = Effects {
            files: vec!["a.rs".into()],
            commands: Vec::new(),
        };
        assert!(plain().effects_summary(&e).contains("1 file changed"));
    }
}
