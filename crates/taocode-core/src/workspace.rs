//! The directory the agent is allowed to touch, and path resolution into it.
//!
//! Every path-taking tool goes through [`Workspace::resolve`]. A model will
//! eventually emit `../../.ssh/id_rsa` — not necessarily maliciously, often
//! just from a wrong mental model of the repository layout — and the answer
//! must be a refusal, not a read.
//!
//! # Why this is not the whole defence
//!
//! Stated plainly, because the opposite impression would be dangerous: this
//! contains *path-taking tools only*. The `bash` tool runs a shell, and a
//! shell can `cd` anywhere the user can. Containment is therefore not a
//! sandbox, and this module does not pretend to be one. What stops a
//! destructive command is the permission prompt showing the user that exact
//! command before it runs. If that prompt is bypassed, nothing here helps.
//!
//! # Symlinks
//!
//! Resolution canonicalises, so a symlink inside the workspace that points
//! outside it resolves to its target and is then refused. That is the point:
//! checking the textual path before following links would let
//! `ln -s /etc ws/etc` defeat the check entirely.

use std::path::{Component, Path, PathBuf};

use crate::errors::ToolError;

/// A rooted directory the agent may operate within.
#[derive(Debug, Clone)]
pub struct Workspace {
    root: PathBuf,
}

impl Workspace {
    /// Root the workspace at `root`, which must exist and be a directory.
    pub fn new(root: impl AsRef<Path>) -> Result<Self, ToolError> {
        let root = root.as_ref();
        let canonical = root
            .canonicalize()
            .map_err(|e| ToolError::new(format!("workspace {}: {e}", root.display())))?;
        if !canonical.is_dir() {
            return Err(ToolError::new(format!(
                "workspace {} is not a directory",
                canonical.display()
            )));
        }
        Ok(Self { root: canonical })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Render `path` relative to the root, for display back to the model.
    ///
    /// Always prefer this in tool output: absolute paths leak the user's
    /// home-directory name and username into the conversation, and therefore
    /// into the request body sent to Chutes.
    pub fn display(&self, path: &Path) -> String {
        let rel = path.strip_prefix(&self.root).unwrap_or(path);
        // The root strips to an empty string, which renders as a blank in tool
        // output and permission prompts — "List " with nothing after it.
        if rel.as_os_str().is_empty() {
            return ".".to_string();
        }
        rel.display().to_string()
    }

    /// Resolve a model-supplied path inside the workspace.
    ///
    /// Accepts a relative path, or an absolute one that already lies inside
    /// the root. Refuses anything that escapes, after following symlinks.
    ///
    /// Works for paths that do not exist yet — needed by `write_file` — by
    /// canonicalising the nearest existing ancestor and re-appending the rest.
    pub fn resolve(&self, path: &str) -> Result<PathBuf, ToolError> {
        let raw = path.trim();
        if raw.is_empty() {
            return Err(ToolError::new("path is empty"));
        }

        let given = Path::new(raw);
        let relative = if given.is_absolute() {
            // An absolute path is accepted only if it is already inside the
            // root. Stripping the prefix and walking the remainder means the
            // symlink checks below apply to it exactly as they do to a
            // relative path.
            given
                .strip_prefix(&self.root)
                .map_err(|_| self.escaped(raw))?
        } else {
            given
        };

        let resolved = self.walk(relative, raw)?;

        if resolved != self.root && !resolved.starts_with(&self.root) {
            return Err(self.escaped(raw));
        }
        Ok(resolved)
    }

    fn escaped(&self, raw: &str) -> ToolError {
        ToolError::new(format!(
            "{raw:?} resolves outside the workspace ({}); refused",
            self.root.display()
        ))
    }

    /// Walk `relative` component by component from the root.
    ///
    /// Done stepwise, rather than by canonicalising the whole path, for two
    /// reasons. `Path::canonicalize` fails when the final component does not
    /// exist, which `write_file` needs; and `..` has to be applied with the
    /// root as a floor, which a lexical pass over the whole string cannot do
    /// safely once symlinks are involved. Each existing component is checked
    /// for being a symlink and followed, so a link inside the workspace that
    /// points out of it is caught at the step that introduces it rather than
    /// slipping through to the end.
    fn walk(&self, relative: &Path, raw: &str) -> Result<PathBuf, ToolError> {
        let mut out = self.root.clone();

        for comp in relative.components() {
            match comp {
                Component::CurDir => {}
                Component::ParentDir => {
                    // The root is the floor. Climbing past it is the escape
                    // this module exists to stop.
                    if out == self.root {
                        return Err(self.escaped(raw));
                    }
                    out.pop();
                }
                Component::Normal(name) => {
                    out.push(name);
                    // Follow a symlink the moment it appears, then re-check.
                    match std::fs::symlink_metadata(&out) {
                        Ok(meta) if meta.file_type().is_symlink() => {
                            let target = out.canonicalize().map_err(|e| {
                                ToolError::new(format!("cannot resolve {raw:?}: {e}"))
                            })?;
                            if !target.starts_with(&self.root) {
                                return Err(self.escaped(raw));
                            }
                            out = target;
                        }
                        _ => {}
                    }
                }
                // A relative path cannot carry these; an absolute one had its
                // prefix stripped above.
                Component::RootDir | Component::Prefix(_) => {}
            }
        }

        Ok(out)
    }

    /// Resolve a path that must already exist as a file.
    pub fn resolve_file(&self, path: &str) -> Result<PathBuf, ToolError> {
        let p = self.resolve(path)?;
        if !p.exists() {
            return Err(ToolError::new(format!("no such file: {path}")));
        }
        if !p.is_file() {
            return Err(ToolError::new(format!("{path} is a directory, not a file")));
        }
        Ok(p)
    }

    /// Resolve a path that must already exist as a directory.
    pub fn resolve_dir(&self, path: &str) -> Result<PathBuf, ToolError> {
        let p = self.resolve(path)?;
        if !p.is_dir() {
            return Err(ToolError::new(format!("{path} is not a directory")));
        }
        Ok(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tmp(PathBuf);

    impl Tmp {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "taocode-ws-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(p.join("src")).unwrap();
            std::fs::write(p.join("src/main.rs"), "fn main() {}\n").unwrap();
            std::fs::write(p.join("README.md"), "# hi\n").unwrap();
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
    fn resolves_a_relative_path() {
        let t = Tmp::new("rel");
        let ws = t.ws();
        let p = ws.resolve("src/main.rs").unwrap();
        assert!(p.ends_with("src/main.rs"));
        assert!(p.starts_with(ws.root()));
    }

    #[test]
    fn dot_dot_cannot_escape() {
        let t = Tmp::new("dotdot");
        let ws = t.ws();
        for bad in [
            "../outside.txt",
            "src/../../outside.txt",
            "../../../../etc/passwd",
        ] {
            let e = ws.resolve(bad).unwrap_err().to_string();
            assert!(e.contains("outside the workspace"), "{bad} -> {e}");
        }
    }

    #[test]
    fn an_absolute_path_outside_is_refused() {
        let t = Tmp::new("abs");
        let ws = t.ws();
        assert!(
            ws.resolve("/etc/passwd")
                .unwrap_err()
                .to_string()
                .contains("outside")
        );
    }

    #[test]
    fn an_absolute_path_inside_is_accepted() {
        let t = Tmp::new("absin");
        let ws = t.ws();
        let inside = ws.root().join("README.md");
        assert!(ws.resolve(inside.to_str().unwrap()).is_ok());
    }

    #[test]
    #[cfg(unix)]
    fn a_symlink_pointing_out_is_refused() {
        // The reason resolution is physical. A textual check would pass this.
        let t = Tmp::new("symlink");
        let ws = t.ws();
        std::os::unix::fs::symlink("/etc", ws.root().join("escape")).unwrap();
        let e = ws.resolve("escape/passwd").unwrap_err().to_string();
        assert!(e.contains("outside the workspace"), "{e}");
    }

    #[test]
    fn a_path_that_does_not_exist_yet_resolves_for_writing() {
        let t = Tmp::new("new");
        let ws = t.ws();
        let p = ws.resolve("src/brand/new/file.rs").unwrap();
        assert!(p.starts_with(ws.root()));
        assert!(!p.exists());
    }

    #[test]
    fn a_new_path_with_dotdot_in_its_tail_cannot_escape() {
        let t = Tmp::new("newescape");
        let ws = t.ws();
        let e = ws
            .resolve("newdir/../../../escape.txt")
            .unwrap_err()
            .to_string();
        assert!(e.contains("outside the workspace"), "{e}");
    }

    #[test]
    fn the_root_itself_resolves() {
        let t = Tmp::new("root");
        let ws = t.ws();
        assert_eq!(ws.resolve(".").unwrap(), ws.root());
    }

    #[test]
    fn empty_path_is_refused() {
        let t = Tmp::new("empty");
        assert!(t.ws().resolve("   ").is_err());
    }

    #[test]
    fn resolve_file_rejects_a_directory() {
        let t = Tmp::new("isdir");
        let ws = t.ws();
        assert!(
            ws.resolve_file("src")
                .unwrap_err()
                .to_string()
                .contains("directory")
        );
        assert!(
            ws.resolve_file("nope.rs")
                .unwrap_err()
                .to_string()
                .contains("no such file")
        );
    }

    #[test]
    fn the_root_displays_as_a_dot_not_an_empty_string() {
        // Otherwise a permission prompt reads "List " with nothing after it.
        let t = Tmp::new("displayroot");
        let ws = t.ws();
        assert_eq!(ws.display(ws.root()), ".");
    }

    #[test]
    fn display_is_relative_so_paths_do_not_leak_the_home_directory() {
        // Tool output goes into the request body sent to Chutes; an absolute
        // path would ship the username with it.
        let t = Tmp::new("display");
        let ws = t.ws();
        let p = ws.resolve("src/main.rs").unwrap();
        assert_eq!(ws.display(&p), "src/main.rs");
    }

    #[test]
    fn a_missing_root_is_an_error_not_a_panic() {
        assert!(Workspace::new("/definitely/not/here/at/all").is_err());
    }

    #[test]
    fn a_file_as_root_is_refused() {
        let t = Tmp::new("fileroot");
        assert!(Workspace::new(t.0.join("README.md")).is_err());
    }
}
