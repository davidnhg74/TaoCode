//! Search tools: `glob` for finding files by name, `grep` for finding content.
//!
//! # Why glob is hand-written
//!
//! A glob crate would be one more dependency for about sixty lines of logic
//! whose semantics have to be understood anyway to document them to a model.
//! The supported syntax is deliberately small — `*`, `**`, `?` — and the
//! matcher is a plain two-pointer backtracker, which is easy to read and fully
//! covered by tests.
//!
//! # Why grep uses the regex crate
//!
//! The *model* supplies the pattern. `regex` guarantees linear-time matching
//! with no backtracking, so a pathological pattern cannot hang the agent. A
//! hand-rolled engine, or a backtracking one, would turn a confused model into
//! a denial of service against the user's own machine.

use serde_json::{Value, json};

use super::{opt_str, req_str};
use crate::errors::ToolError;
use crate::permission::{PermissionRequest, Risk};
use crate::workspace::Workspace;

/// Most files walked before a search gives up.
///
/// A bound is necessary: these tools run unattended, and an accidental walk of
/// a huge tree costs wall-clock time and, once the output is fed back, tokens.
const MAX_FILES_SCANNED: usize = 20_000;

/// Most matches reported.
const MAX_MATCHES: usize = 200;

/// Directories never walked. Build output and dependency trees are enormous,
/// rarely what was meant, and expensive once their contents reach the context.
const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".venv",
    "__pycache__",
    ".next",
];

pub struct Glob;

impl super::Tool for Glob {
    fn name(&self) -> &'static str {
        "glob"
    }

    fn description(&self) -> &'static str {
        "Find files by path pattern. Supports '*' (within a path segment), '**' (across \
         segments) and '?' (single character), e.g. '**/*.rs' or 'src/**/test_*.py'. \
         Returns paths relative to the project root."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Glob pattern, e.g. '**/*.rs'." }
            },
            "required": ["pattern"]
        })
    }

    fn risk(&self) -> Risk {
        Risk::Read
    }

    fn permission_request(
        &self,
        _ws: &Workspace,
        args: &Value,
    ) -> Result<PermissionRequest, ToolError> {
        let pattern = req_str(args, "pattern")?;
        Ok(PermissionRequest {
            tool: self.name().into(),
            risk: self.risk(),
            summary: format!("Find files matching {pattern}"),
            detail: None,
            subject: pattern,
        })
    }

    fn run(&self, ws: &Workspace, args: &Value) -> Result<String, ToolError> {
        let pattern = req_str(args, "pattern")?;
        if pattern.trim().is_empty() {
            return Err(ToolError::new("pattern is empty"));
        }

        let mut hits = Vec::new();
        let mut scanned = 0usize;
        walk(ws.root(), &mut scanned, &mut |path| {
            let rel = ws.display(path);
            if glob_match(&pattern, &rel) {
                hits.push(rel);
            }
        })?;

        hits.sort_unstable();
        if hits.is_empty() {
            return Ok(format!(
                "no files match {pattern:?}. Note that patterns are matched against paths \
                 relative to the project root, so use '**/*.rs' rather than '*.rs' to \
                 search subdirectories."
            ));
        }
        let total = hits.len();
        hits.truncate(MAX_MATCHES);
        let mut out = hits.join("\n");
        if total > MAX_MATCHES {
            out.push_str(&format!(
                "\n[... {} more matches omitted]",
                total - MAX_MATCHES
            ));
        }
        Ok(out)
    }
}

pub struct Grep;

impl super::Tool for Grep {
    fn name(&self) -> &'static str {
        "grep"
    }

    fn description(&self) -> &'static str {
        "Search file contents with a regular expression. Returns matching lines as \
         'path:line: text'. Optionally restrict which files are searched with a glob."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Regular expression." },
                "path_glob": { "type": "string", "description": "Optional glob limiting which files are searched, e.g. '**/*.rs'." }
            },
            "required": ["pattern"]
        })
    }

    fn risk(&self) -> Risk {
        Risk::Read
    }

    fn permission_request(
        &self,
        _ws: &Workspace,
        args: &Value,
    ) -> Result<PermissionRequest, ToolError> {
        let pattern = req_str(args, "pattern")?;
        Ok(PermissionRequest {
            tool: self.name().into(),
            risk: self.risk(),
            summary: format!("Search for /{pattern}/"),
            detail: None,
            subject: pattern,
        })
    }

    fn run(&self, ws: &Workspace, args: &Value) -> Result<String, ToolError> {
        let pattern = req_str(args, "pattern")?;
        let path_glob = opt_str(args, "path_glob")?;

        let re = regex::Regex::new(&pattern).map_err(|e| {
            ToolError::new(format!(
                "{pattern:?} is not a valid regular expression: {e}. Remember that \
                 backslashes must be escaped in JSON."
            ))
        })?;

        let mut hits: Vec<String> = Vec::new();
        let mut scanned = 0usize;
        let mut truncated = false;

        walk(ws.root(), &mut scanned, &mut |path| {
            if truncated {
                return;
            }
            let rel = ws.display(path);
            if let Some(g) = &path_glob
                && !glob_match(g, &rel)
            {
                return;
            }
            // Binary files are skipped silently: a model asking to grep a repo
            // does not mean "and also dump the bytes of every PNG".
            let Ok(bytes) = std::fs::read(path) else {
                return;
            };
            let Ok(text) = String::from_utf8(bytes) else {
                return;
            };

            for (i, line) in text.lines().enumerate() {
                if re.is_match(line) {
                    // Long minified lines would otherwise dominate the output.
                    let shown: String = line.trim().chars().take(300).collect();
                    hits.push(format!("{rel}:{}: {shown}", i + 1));
                    if hits.len() >= MAX_MATCHES {
                        truncated = true;
                        return;
                    }
                }
            }
        })?;

        if hits.is_empty() {
            return Ok(format!("no matches for /{pattern}/"));
        }
        let mut out = hits.join("\n");
        if truncated {
            out.push_str(&format!(
                "\n[... stopped at {MAX_MATCHES} matches; narrow the pattern or set path_glob]"
            ));
        }
        Ok(out)
    }
}

// --- walking ---------------------------------------------------------------

/// Visit every file under `root`, skipping noise directories.
///
/// Does not follow directory symlinks. A link back up the tree would otherwise
/// make this loop forever, and `Workspace` already treats links out of the
/// tree as an escape.
fn walk(
    root: &std::path::Path,
    scanned: &mut usize,
    visit: &mut impl FnMut(&std::path::Path),
) -> Result<(), ToolError> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if *scanned >= MAX_FILES_SCANNED {
                return Ok(());
            }
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };

            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                let name = entry.file_name().to_string_lossy().to_string();
                if SKIP_DIRS.contains(&name.as_str()) {
                    continue;
                }
                stack.push(path);
            } else if ft.is_file() {
                *scanned += 1;
                visit(&path);
            }
        }
    }
    Ok(())
}

// --- glob ------------------------------------------------------------------

/// Match `text` against a glob `pattern`.
///
/// `**` crosses path separators; `*` and `?` do not. Implemented as a
/// two-pointer backtracker rather than by compiling to a regex, so the
/// semantics are exactly what the docstring the model reads says they are.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    match_from(&p, 0, &t, 0)
}

/// Recursive glob match from `pi` in the pattern and `ti` in the text.
///
/// Recursive rather than a single-backtrack loop because a pattern can contain
/// more than one star: in `**/*.rs`, when the inner `*` runs into a `/` the
/// matcher has to reconsider how much the outer `**` consumed. A matcher that
/// remembers only the most recent star cannot do that, and silently fails to
/// match `src/deep/nested.rs` — which is the single most common glob a user
/// will type.
///
/// Worst-case cost is exponential in the number of stars, which is fine here:
/// patterns are a handful of characters and paths are short. The file-count
/// bound in [`MAX_FILES_SCANNED`] caps how often this is called.
fn match_from(p: &[char], pi: usize, t: &[char], ti: usize) -> bool {
    if pi == p.len() {
        return ti == t.len();
    }

    match p[pi] {
        '*' => {
            let double = pi + 1 < p.len() && p[pi + 1] == '*';
            if double {
                // `**` spans path separators. Skip a following '/' so that
                // `**/*.rs` also matches a file at the root, which is what
                // someone typing it means.
                let mut next = pi + 2;
                if next < p.len() && p[next] == '/' {
                    next += 1;
                }
                (ti..=t.len()).any(|k| match_from(p, next, t, k))
            } else {
                // `*` stops at a path separator.
                let mut k = ti;
                loop {
                    if match_from(p, pi + 1, t, k) {
                        return true;
                    }
                    if k == t.len() || t[k] == '/' {
                        return false;
                    }
                    k += 1;
                }
            }
        }
        '?' => ti < t.len() && t[ti] != '/' && match_from(p, pi + 1, t, ti + 1),
        c => ti < t.len() && t[ti] == c && match_from(p, pi + 1, t, ti + 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::Tool;
    use serde_json::json;

    struct Tmp(std::path::PathBuf);

    impl Tmp {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "taocode-search-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(p.join("src/deep")).unwrap();
            std::fs::create_dir_all(p.join("node_modules/junk")).unwrap();
            std::fs::create_dir_all(p.join("tests")).unwrap();
            std::fs::write(p.join("main.rs"), "fn main() { todo!() }\n").unwrap();
            std::fs::write(p.join("src/lib.rs"), "pub fn alpha() {}\n// TODO: fix\n").unwrap();
            std::fs::write(p.join("src/deep/nested.rs"), "pub fn beta() {}\n").unwrap();
            std::fs::write(p.join("tests/test_it.py"), "def test_x():\n    pass\n").unwrap();
            std::fs::write(p.join("README.md"), "# docs\nTODO: write\n").unwrap();
            std::fs::write(p.join("node_modules/junk/huge.js"), "TODO nope\n").unwrap();
            Self(p)
        }
        fn ws(&self) -> Workspace {
            Workspace::new(&self.0).unwrap()
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // --- glob matcher -----------------------------------------------------

    #[test]
    fn star_does_not_cross_a_path_separator() {
        assert!(glob_match("*.rs", "main.rs"));
        assert!(!glob_match("*.rs", "src/lib.rs"));
        assert!(glob_match("src/*.rs", "src/lib.rs"));
        assert!(!glob_match("src/*.rs", "src/deep/nested.rs"));
    }

    #[test]
    fn double_star_crosses_separators() {
        assert!(glob_match("**/*.rs", "src/deep/nested.rs"));
        assert!(glob_match("src/**/*.rs", "src/deep/nested.rs"));
        assert!(glob_match("**/test_*.py", "tests/test_it.py"));
    }

    #[test]
    fn double_star_also_matches_zero_segments() {
        // `**/*.rs` must find a file at the root, which is what a user means.
        assert!(glob_match("**/*.rs", "main.rs"));
        assert!(glob_match("src/**/*.rs", "src/lib.rs"));
    }

    #[test]
    fn question_mark_matches_one_non_separator_char() {
        assert!(glob_match("?.rs", "a.rs"));
        assert!(!glob_match("?.rs", "ab.rs"));
        assert!(!glob_match("a?b", "a/b"));
    }

    #[test]
    fn literal_patterns_and_mismatches() {
        assert!(glob_match("README.md", "README.md"));
        assert!(!glob_match("README.md", "readme.md"));
        assert!(!glob_match("*.rs", "lib.py"));
        assert!(glob_match("*", "anything"));
    }

    #[test]
    fn empty_text_matches_only_star_patterns() {
        assert!(glob_match("*", ""));
        assert!(glob_match("**", ""));
        assert!(!glob_match("a", ""));
    }

    // --- glob tool --------------------------------------------------------

    #[test]
    fn glob_tool_finds_nested_files_and_skips_node_modules() {
        let t = Tmp::new("glob");
        let out = Glob.run(&t.ws(), &json!({"pattern": "**/*.rs"})).unwrap();
        assert!(out.contains("main.rs"), "{out}");
        assert!(out.contains("src/lib.rs"), "{out}");
        assert!(out.contains("src/deep/nested.rs"), "{out}");
        assert!(
            !out.contains("node_modules"),
            "dependency trees must be skipped: {out}"
        );
    }

    #[test]
    fn glob_tool_explains_itself_when_nothing_matches() {
        // A bare '*.rs' finding nothing is the commonest model mistake here,
        // so the empty result teaches the fix.
        let t = Tmp::new("globnone");
        let out = Glob.run(&t.ws(), &json!({"pattern": "*.zzz"})).unwrap();
        assert!(out.contains("no files match"), "{out}");
        assert!(
            out.contains("**/*.rs"),
            "should hint at recursive syntax: {out}"
        );
    }

    #[test]
    fn glob_tool_rejects_an_empty_pattern() {
        let t = Tmp::new("globempty");
        assert!(Glob.run(&t.ws(), &json!({"pattern": "  "})).is_err());
    }

    // --- grep tool --------------------------------------------------------

    #[test]
    fn grep_reports_path_line_and_text() {
        let t = Tmp::new("grep");
        let out = Grep.run(&t.ws(), &json!({"pattern": "TODO"})).unwrap();
        assert!(out.contains("src/lib.rs:2: // TODO: fix"), "{out}");
        assert!(out.contains("README.md:2: TODO: write"), "{out}");
        assert!(!out.contains("node_modules"), "{out}");
    }

    #[test]
    fn grep_honours_a_path_glob() {
        let t = Tmp::new("grepglob");
        let out = Grep
            .run(&t.ws(), &json!({"pattern": "TODO", "path_glob": "**/*.md"}))
            .unwrap();
        assert!(out.contains("README.md"), "{out}");
        assert!(!out.contains("lib.rs"), "{out}");
    }

    #[test]
    fn grep_supports_real_regex() {
        let t = Tmp::new("grepre");
        let out = Grep
            .run(&t.ws(), &json!({"pattern": r"pub fn \w+"}))
            .unwrap();
        assert!(out.contains("alpha"), "{out}");
        assert!(out.contains("beta"), "{out}");
    }

    #[test]
    fn grep_reports_an_invalid_regex_recoverably() {
        let t = Tmp::new("grepbad");
        let e = Grep
            .run(&t.ws(), &json!({"pattern": "("}))
            .unwrap_err()
            .to_string();
        assert!(e.contains("not a valid regular expression"), "{e}");
        assert!(
            e.contains("backslashes"),
            "should warn about JSON escaping: {e}"
        );
    }

    #[test]
    fn grep_says_so_when_there_are_no_matches() {
        let t = Tmp::new("grepnone");
        let out = Grep
            .run(&t.ws(), &json!({"pattern": "zzzznotpresent"}))
            .unwrap();
        assert!(out.contains("no matches"), "{out}");
    }

    #[test]
    fn grep_skips_binary_files_without_erroring() {
        let t = Tmp::new("grepbin");
        std::fs::write(t.0.join("blob.bin"), [0xff, 0xfe, 0x00]).unwrap();
        assert!(Grep.run(&t.ws(), &json!({"pattern": "TODO"})).is_ok());
    }

    #[test]
    fn search_tools_are_read_risk_so_they_never_prompt() {
        let t = Tmp::new("risk");
        let ws = t.ws();
        assert_eq!(Glob.risk(), Risk::Read);
        assert_eq!(Grep.risk(), Risk::Read);
        assert!(
            Grep.permission_request(&ws, &json!({"pattern": "x"}))
                .unwrap()
                .risk
                .is_auto_approved()
        );
    }
}
