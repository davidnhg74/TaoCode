//! File tools: read, list, edit, write.
//!
//! `edit_file` is exact-string replacement with a uniqueness requirement,
//! which is the riskiest design choice in this module and worth justifying.
//! The alternative — line numbers — is worse in practice: a model's idea of
//! line numbering drifts as soon as it makes one edit, and a stale line number
//! silently corrupts the wrong part of a file. An exact string that no longer
//! matches fails loudly instead, and the failure message tells the model to
//! re-read.
//!
//! The Phase 0 gate measured zero exact-match failures across three models, so
//! a line-range fallback has not been needed. If that metric degrades on real
//! repositories, this is where it would go.

use serde_json::{Value, json};

use super::{opt_bool, req_str};
use crate::errors::ToolError;
use crate::permission::{PermissionRequest, Risk};
use crate::workspace::Workspace;

/// Lines of context shown around an edit in a permission prompt.
const DIFF_CONTEXT: usize = 3;

/// Entries listed before `list_dir` stops.
const MAX_ENTRIES: usize = 500;

pub struct ReadFile;

impl super::Tool for ReadFile {
    fn name(&self) -> &'static str {
        "read_file"
    }

    fn description(&self) -> &'static str {
        "Read a text file and return its contents with line numbers. Always read a file \
         before editing it; never guess what it contains."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Path relative to the project root." },
                "start_line": { "type": "integer", "description": "Optional 1-based first line." },
                "end_line": { "type": "integer", "description": "Optional 1-based last line, inclusive." }
            },
            "required": ["path"]
        })
    }

    fn risk(&self) -> Risk {
        Risk::Read
    }

    fn permission_request(
        &self,
        ws: &Workspace,
        args: &Value,
    ) -> Result<PermissionRequest, ToolError> {
        let path = req_str(args, "path")?;
        let resolved = ws.resolve_file(&path)?;
        Ok(PermissionRequest {
            tool: self.name().into(),
            risk: self.risk(),
            summary: format!("Read {}", ws.display(&resolved)),
            detail: None,
            subject: ws.display(&resolved),
        })
    }

    fn run(&self, ws: &Workspace, args: &Value) -> Result<String, ToolError> {
        let path = req_str(args, "path")?;
        let resolved = ws.resolve_file(&path)?;
        let text = read_text(&resolved)?;

        let start = usize_arg(args, "start_line")?.unwrap_or(1).max(1);
        let end = usize_arg(args, "end_line")?.unwrap_or(usize::MAX);
        if end < start {
            return Err(ToolError::new(format!(
                "end_line ({end}) is before start_line ({start})"
            )));
        }

        let total = text.lines().count();
        let mut out = String::new();
        for (i, line) in text.lines().enumerate() {
            let n = i + 1;
            if n < start || n > end {
                continue;
            }
            out.push_str(&format!("{n:>6}\t{line}\n"));
        }

        if out.is_empty() {
            return Ok(if total == 0 {
                format!("{} is empty", ws.display(&resolved))
            } else {
                format!("no lines in range {start}..={end}; the file has {total} lines")
            });
        }
        Ok(out)
    }
}

pub struct ListDir;

impl super::Tool for ListDir {
    fn name(&self) -> &'static str {
        "list_dir"
    }

    fn description(&self) -> &'static str {
        "List the entries of a directory. Directories are suffixed with '/'. Use '.' for \
         the project root."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Directory relative to the project root. Defaults to '.'." }
            },
            "required": []
        })
    }

    fn risk(&self) -> Risk {
        Risk::Read
    }

    fn permission_request(
        &self,
        ws: &Workspace,
        args: &Value,
    ) -> Result<PermissionRequest, ToolError> {
        let path = super::opt_str(args, "path")?.unwrap_or_else(|| ".".into());
        let resolved = ws.resolve_dir(&path)?;
        Ok(PermissionRequest {
            tool: self.name().into(),
            risk: self.risk(),
            summary: format!("List {}", ws.display(&resolved)),
            detail: None,
            subject: ws.display(&resolved),
        })
    }

    fn run(&self, ws: &Workspace, args: &Value) -> Result<String, ToolError> {
        let path = super::opt_str(args, "path")?.unwrap_or_else(|| ".".into());
        let resolved = ws.resolve_dir(&path)?;

        let mut entries: Vec<String> = Vec::new();
        let iter = std::fs::read_dir(&resolved)
            .map_err(|e| ToolError::new(format!("cannot read {path}: {e}")))?;
        for entry in iter.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            // `.git` is noise that costs real tokens and helps no task.
            if name == ".git" {
                continue;
            }
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            entries.push(if is_dir { format!("{name}/") } else { name });
        }
        entries.sort_unstable();

        if entries.is_empty() {
            return Ok(format!("{} is empty", ws.display(&resolved)));
        }
        let truncated = entries.len() > MAX_ENTRIES;
        entries.truncate(MAX_ENTRIES);
        let mut out = entries.join("\n");
        if truncated {
            out.push_str("\n[... more entries omitted; list a subdirectory instead]");
        }
        Ok(out)
    }
}

pub struct EditFile;

impl super::Tool for EditFile {
    fn name(&self) -> &'static str {
        "edit_file"
    }

    fn description(&self) -> &'static str {
        "Replace an exact string in a file. `old_string` must appear EXACTLY ONCE, \
         including all whitespace and indentation. Read the file first. Prefer this over \
         write_file for changing an existing file."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Path relative to the project root." },
                "old_string": { "type": "string", "description": "Exact text to replace, unique within the file." },
                "new_string": { "type": "string", "description": "Replacement text. Empty string deletes." }
            },
            "required": ["path", "old_string", "new_string"]
        })
    }

    fn risk(&self) -> Risk {
        Risk::Write
    }

    fn permission_request(
        &self,
        ws: &Workspace,
        args: &Value,
    ) -> Result<PermissionRequest, ToolError> {
        let path = req_str(args, "path")?;
        let old = req_str(args, "old_string")?;
        let new = req_str(args, "new_string")?;
        let resolved = ws.resolve_file(&path)?;
        let text = read_text(&resolved)?;
        // Validate the match before asking: there is no point prompting a
        // person to approve an edit that cannot be applied.
        check_unique(&text, &old)?;
        let shown = ws.display(&resolved);
        Ok(PermissionRequest {
            tool: self.name().into(),
            risk: self.risk(),
            summary: format!("Edit {shown}"),
            detail: Some(render_diff(&shown, &old, &new)),
            subject: shown,
        })
    }

    fn run(&self, ws: &Workspace, args: &Value) -> Result<String, ToolError> {
        let path = req_str(args, "path")?;
        let old = req_str(args, "old_string")?;
        let new = req_str(args, "new_string")?;
        let resolved = ws.resolve_file(&path)?;
        let text = read_text(&resolved)?;
        check_unique(&text, &old)?;

        let updated = text.replacen(&old, &new, 1);
        std::fs::write(&resolved, &updated)
            .map_err(|e| ToolError::new(format!("cannot write {path}: {e}")))?;

        let before = text.lines().count();
        let after = updated.lines().count();
        Ok(format!(
            "edited {} ({} lines -> {} lines)",
            ws.display(&resolved),
            before,
            after
        ))
    }
}

pub struct WriteFile;

impl super::Tool for WriteFile {
    fn name(&self) -> &'static str {
        "write_file"
    }

    fn description(&self) -> &'static str {
        "Write a file, replacing it entirely if it already exists. Creates parent \
         directories. For changing part of an existing file, use edit_file instead."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Path relative to the project root." },
                "content": { "type": "string", "description": "Full file contents." },
                "create_dirs": { "type": "boolean", "description": "Create missing parent directories. Default true." }
            },
            "required": ["path", "content"]
        })
    }

    fn risk(&self) -> Risk {
        Risk::Write
    }

    fn permission_request(
        &self,
        ws: &Workspace,
        args: &Value,
    ) -> Result<PermissionRequest, ToolError> {
        let path = req_str(args, "path")?;
        let content = req_str(args, "content")?;
        let resolved = ws.resolve(&path)?;
        let shown = ws.display(&resolved);
        let exists = resolved.is_file();

        // Overwriting is materially more dangerous than creating, so the
        // prompt says which one this is rather than leaving it to be inferred.
        let mut detail = String::new();
        if exists {
            let old = read_text(&resolved).unwrap_or_default();
            detail.push_str(&format!(
                "OVERWRITES existing file ({} lines will be replaced by {} lines)\n\n",
                old.lines().count(),
                content.lines().count()
            ));
        } else {
            detail.push_str(&format!(
                "creates new file ({} lines)\n\n",
                content.lines().count()
            ));
        }
        for line in content.lines().take(40) {
            detail.push_str("+ ");
            detail.push_str(line);
            detail.push('\n');
        }
        if content.lines().count() > 40 {
            detail.push_str("+ ...\n");
        }

        Ok(PermissionRequest {
            tool: self.name().into(),
            risk: self.risk(),
            summary: format!("{} {shown}", if exists { "Overwrite" } else { "Create" }),
            detail: Some(detail),
            subject: shown,
        })
    }

    fn run(&self, ws: &Workspace, args: &Value) -> Result<String, ToolError> {
        let path = req_str(args, "path")?;
        let content = req_str(args, "content")?;
        let create_dirs = opt_bool(args, "create_dirs")?.unwrap_or(true);
        let resolved = ws.resolve(&path)?;

        if resolved.is_dir() {
            return Err(ToolError::new(format!("{path} is a directory")));
        }
        if create_dirs
            && let Some(parent) = resolved.parent()
            && !parent.exists()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| ToolError::new(format!("cannot create {}: {e}", parent.display())))?;
        }

        let existed = resolved.is_file();
        std::fs::write(&resolved, &content)
            .map_err(|e| ToolError::new(format!("cannot write {path}: {e}")))?;
        Ok(format!(
            "{} {} ({} lines)",
            if existed { "overwrote" } else { "created" },
            ws.display(&resolved),
            content.lines().count()
        ))
    }
}

// --- shared helpers --------------------------------------------------------

/// Read a file as UTF-8, with a message a model can act on.
fn read_text(path: &std::path::Path) -> Result<String, ToolError> {
    let bytes = std::fs::read(path)
        .map_err(|e| ToolError::new(format!("cannot read {}: {e}", path.display())))?;
    String::from_utf8(bytes).map_err(|_| {
        ToolError::new(format!(
            "{} is not valid UTF-8 text; it looks like a binary file",
            path.display()
        ))
    })
}

/// Require that `needle` appears exactly once in `haystack`.
///
/// The error text is doing real work. Phase 0 showed models recovering from
/// messages like these, so they say what to do next rather than only what went
/// wrong.
fn check_unique(haystack: &str, needle: &str) -> Result<(), ToolError> {
    if needle.is_empty() {
        return Err(ToolError::new(
            "old_string is empty. Provide the exact text to replace.".to_string(),
        ));
    }
    match haystack.matches(needle).count() {
        1 => Ok(()),
        0 => Err(ToolError::new(
            "old_string was not found in the file. It must match EXACTLY, including \
             whitespace, indentation and line breaks. Read the file again and copy the \
             text verbatim."
                .to_string(),
        )),
        n => Err(ToolError::new(format!(
            "old_string appears {n} times, so the edit is ambiguous. Include more \
             surrounding lines to make it unique."
        ))),
    }
}

/// A compact diff for a permission prompt.
///
/// Not a real unified diff — it shows the replaced block against its
/// replacement, which is exactly what the user is approving, with a little
/// surrounding context for orientation.
fn render_diff(path: &str, old: &str, new: &str) -> String {
    let mut out = format!("--- {path}\n+++ {path}\n");
    for line in old.lines().take(DIFF_CONTEXT * 4) {
        out.push_str("- ");
        out.push_str(line);
        out.push('\n');
    }
    if old.lines().count() > DIFF_CONTEXT * 4 {
        out.push_str("- ...\n");
    }
    for line in new.lines().take(DIFF_CONTEXT * 4) {
        out.push_str("+ ");
        out.push_str(line);
        out.push('\n');
    }
    if new.lines().count() > DIFF_CONTEXT * 4 {
        out.push_str("+ ...\n");
    }
    if new.is_empty() {
        out.push_str("(deletes the text above)\n");
    }
    out
}

fn usize_arg(args: &Value, key: &str) -> Result<Option<usize>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .map(|v| Some(v as usize))
            .ok_or_else(|| ToolError::new(format!("{key:?} must be a positive integer"))),
        // Models send "12" for integer fields often enough to accept it.
        Some(Value::String(s)) => s
            .trim()
            .parse::<usize>()
            .map(Some)
            .map_err(|_| ToolError::new(format!("{key:?} must be an integer, got {s:?}"))),
        Some(_) => Err(ToolError::new(format!("{key:?} must be an integer"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{Tool, ToolRegistry};
    use serde_json::json;

    struct Tmp(std::path::PathBuf);

    impl Tmp {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "taocode-fs-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(p.join("src")).unwrap();
            std::fs::write(
                p.join("src/lib.rs"),
                "fn one() {}\nfn two() {}\nfn dup() {}\nfn dup() {}\n",
            )
            .unwrap();
            std::fs::write(p.join("README.md"), "# project\n").unwrap();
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

    #[test]
    fn read_file_numbers_lines() {
        let t = Tmp::new("read");
        let out = ReadFile
            .run(&t.ws(), &json!({"path": "src/lib.rs"}))
            .unwrap();
        assert!(out.contains("     1\tfn one() {}"), "{out}");
        assert!(out.contains("     4\tfn dup() {}"), "{out}");
    }

    #[test]
    fn read_file_honours_a_line_range() {
        let t = Tmp::new("range");
        let out = ReadFile
            .run(
                &t.ws(),
                &json!({"path": "src/lib.rs", "start_line": 2, "end_line": 3}),
            )
            .unwrap();
        assert!(!out.contains("fn one"), "{out}");
        assert!(out.contains("fn two"), "{out}");
        assert!(out.lines().count() == 2, "{out}");
    }

    #[test]
    fn read_file_rejects_an_inverted_range() {
        let t = Tmp::new("badrange");
        let e = ReadFile
            .run(
                &t.ws(),
                &json!({"path": "src/lib.rs", "start_line": 9, "end_line": 2}),
            )
            .unwrap_err()
            .to_string();
        assert!(e.contains("before start_line"), "{e}");
    }

    #[test]
    fn read_file_reports_a_missing_file_recoverably() {
        let t = Tmp::new("missing");
        let e = ReadFile
            .run(&t.ws(), &json!({"path": "nope.rs"}))
            .unwrap_err()
            .to_string();
        assert!(e.contains("no such file"), "{e}");
    }

    #[test]
    fn read_file_refuses_to_escape_the_workspace() {
        let t = Tmp::new("escape");
        let e = ReadFile
            .run(&t.ws(), &json!({"path": "../../../etc/passwd"}))
            .unwrap_err()
            .to_string();
        assert!(e.contains("outside the workspace"), "{e}");
    }

    #[test]
    fn read_file_rejects_binary_content() {
        let t = Tmp::new("binary");
        std::fs::write(t.0.join("blob.bin"), [0xff, 0xfe, 0x00, 0x01]).unwrap();
        let e = ReadFile
            .run(&t.ws(), &json!({"path": "blob.bin"}))
            .unwrap_err()
            .to_string();
        assert!(e.contains("binary"), "{e}");
    }

    #[test]
    fn list_dir_marks_directories_and_hides_git() {
        let t = Tmp::new("list");
        std::fs::create_dir_all(t.0.join(".git/objects")).unwrap();
        let out = ListDir.run(&t.ws(), &json!({})).unwrap();
        assert!(out.contains("src/"), "{out}");
        assert!(out.contains("README.md"), "{out}");
        assert!(!out.contains(".git"), "'.git' is token noise: {out}");
    }

    #[test]
    fn list_dir_defaults_to_the_root() {
        let t = Tmp::new("listdefault");
        assert_eq!(
            ListDir.run(&t.ws(), &json!({})).unwrap(),
            ListDir.run(&t.ws(), &json!({"path": "."})).unwrap()
        );
    }

    #[test]
    fn edit_file_replaces_a_unique_string() {
        let t = Tmp::new("edit");
        let ws = t.ws();
        let out = EditFile
            .run(&ws, &json!({"path": "src/lib.rs", "old_string": "fn one() {}", "new_string": "fn uno() {}"}))
            .unwrap();
        assert!(out.contains("edited"), "{out}");
        let text = std::fs::read_to_string(t.0.join("src/lib.rs")).unwrap();
        assert!(text.contains("fn uno() {}"));
        assert!(!text.contains("fn one() {}"));
    }

    #[test]
    fn edit_file_refuses_an_ambiguous_match_and_says_why() {
        // The message must tell the model how to recover, not just complain.
        let t = Tmp::new("ambiguous");
        let e = EditFile
            .run(
                &t.ws(),
                &json!({"path": "src/lib.rs", "old_string": "fn dup() {}", "new_string": "x"}),
            )
            .unwrap_err()
            .to_string();
        assert!(e.contains("appears 2 times"), "{e}");
        assert!(e.contains("more surrounding lines"), "{e}");
        // And it must not have modified anything.
        let text = std::fs::read_to_string(t.0.join("src/lib.rs")).unwrap();
        assert_eq!(text.matches("fn dup() {}").count(), 2);
    }

    #[test]
    fn edit_file_refuses_a_missing_match_and_says_to_re_read() {
        let t = Tmp::new("nomatch");
        let e = EditFile
            .run(
                &t.ws(),
                &json!({"path": "src/lib.rs", "old_string": "fn absent()", "new_string": "x"}),
            )
            .unwrap_err()
            .to_string();
        assert!(e.contains("not found"), "{e}");
        assert!(e.contains("Read the file again"), "{e}");
    }

    #[test]
    fn edit_file_rejects_an_empty_old_string() {
        let t = Tmp::new("emptyold");
        assert!(
            EditFile
                .run(
                    &t.ws(),
                    &json!({"path": "src/lib.rs", "old_string": "", "new_string": "x"})
                )
                .is_err()
        );
    }

    #[test]
    fn edit_file_can_delete_by_replacing_with_empty() {
        let t = Tmp::new("delete");
        EditFile
            .run(
                &t.ws(),
                &json!({"path": "src/lib.rs", "old_string": "fn two() {}\n", "new_string": ""}),
            )
            .unwrap();
        let text = std::fs::read_to_string(t.0.join("src/lib.rs")).unwrap();
        assert!(!text.contains("fn two"));
    }

    #[test]
    fn edit_permission_prompt_contains_the_actual_diff() {
        // A user approving an edit must see the change, not a description.
        let t = Tmp::new("editprompt");
        let req = EditFile
            .permission_request(
                &t.ws(),
                &json!({"path": "src/lib.rs", "old_string": "fn one() {}", "new_string": "fn uno() {}"}),
            )
            .unwrap();
        let detail = req.detail.unwrap();
        assert!(detail.contains("- fn one() {}"), "{detail}");
        assert!(detail.contains("+ fn uno() {}"), "{detail}");
        assert_eq!(req.risk, Risk::Write);
        assert_eq!(req.subject, "src/lib.rs");
    }

    #[test]
    fn edit_permission_fails_early_if_the_edit_cannot_apply() {
        // Better than prompting someone to approve an impossible change.
        let t = Tmp::new("editearly");
        assert!(
            EditFile
                .permission_request(
                    &t.ws(),
                    &json!({"path": "src/lib.rs", "old_string": "nope", "new_string": "x"})
                )
                .is_err()
        );
    }

    #[test]
    fn write_file_creates_parent_directories() {
        let t = Tmp::new("write");
        let ws = t.ws();
        let out = WriteFile
            .run(&ws, &json!({"path": "a/b/c/new.txt", "content": "hi\n"}))
            .unwrap();
        assert!(out.contains("created"), "{out}");
        assert_eq!(
            std::fs::read_to_string(t.0.join("a/b/c/new.txt")).unwrap(),
            "hi\n"
        );
    }

    #[test]
    fn write_file_reports_overwrite_distinctly() {
        let t = Tmp::new("overwrite");
        let ws = t.ws();
        let req = WriteFile
            .permission_request(&ws, &json!({"path": "README.md", "content": "replaced\n"}))
            .unwrap();
        assert!(req.summary.starts_with("Overwrite"), "{}", req.summary);
        assert!(req.detail.unwrap().contains("OVERWRITES"));

        let req2 = WriteFile
            .permission_request(&ws, &json!({"path": "brand-new.md", "content": "x\n"}))
            .unwrap();
        assert!(req2.summary.starts_with("Create"), "{}", req2.summary);
    }

    #[test]
    fn write_file_refuses_to_escape_the_workspace() {
        let t = Tmp::new("writeescape");
        assert!(
            WriteFile
                .run(&t.ws(), &json!({"path": "../pwned.txt", "content": "x"}))
                .unwrap_err()
                .to_string()
                .contains("outside the workspace")
        );
    }

    #[test]
    fn write_file_refuses_a_directory_target() {
        let t = Tmp::new("writedir");
        assert!(
            WriteFile
                .run(&t.ws(), &json!({"path": "src", "content": "x"}))
                .is_err()
        );
    }

    #[test]
    fn registry_dispatch_matches_direct_calls() {
        let t = Tmp::new("dispatch");
        let ws = t.ws();
        let r = ToolRegistry::builtin();
        let via = r
            .run("read_file", &ws, &json!({"path": "README.md"}))
            .unwrap();
        let direct = ReadFile.run(&ws, &json!({"path": "README.md"})).unwrap();
        assert_eq!(via, direct);
    }

    #[test]
    fn stringly_typed_line_numbers_are_accepted() {
        let t = Tmp::new("strline");
        let out = ReadFile
            .run(
                &t.ws(),
                &json!({"path": "src/lib.rs", "start_line": "2", "end_line": "2"}),
            )
            .unwrap();
        assert!(out.contains("fn two"), "{out}");
    }
}
