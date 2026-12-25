//! Skills: instructions for a certain kind of task that the model only reads when it needs them.

use std::path::{Path, PathBuf};
use std::{env, fs};

use globset::Glob;
use ignore::WalkBuilder;
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::config::Entry;
use crate::markdown;
use crate::paths::Paths;

const FILE: &str = "SKILL.md";
/// How deep below a folder with skills they may lie.
const MAX_DEPTH: usize = 6;
/// How many of the files that belong to a skill are listed.
const MAX_FILES: usize = 10;
const IGNORED: [&str; 5] = ["node_modules", ".git", ".venv", "venv", "__pycache__"];

const ABOUT_OPENCODE: &str = "Use this skill for any question about OpenCode itself, including how OpenCode works, \
    using or configuring it, migrating from V1 to V2, troubleshooting it, developing plugins or integrations, using \
    the OpenCode SDK, clients, server, or API, and contributing to the OpenCode codebase. Also use it for OpenCode \
    agents, commands, skills, tools, permissions, MCP servers, providers, models, themes, keybinds, formatters, the \
    CLI, TUI, desktop app, and web app.";
const ABOUT_REPORT: &str = "Use when the user wants to report an opencode issue or bug. Collect standard diagnostics, \
    add user-specific reproduction context, and publish the issue with GitHub CLI.";

#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    /// `false` if only the user can bring it up.
    autoinvoke: Option<bool>,
    /// Nothing for those that come with the server.
    file: Option<PathBuf>,
    text: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Head {
    name: Option<String>,
    description: Option<String>,
    metadata: Option<Value>,
    disable_model_invocation: Option<Value>,
}

/// All skills that count in a folder. Of two with the same ID the later one wins.
pub fn all(entries: &[Entry], paths: &Paths, here: &Path) -> IndexMap<String, Skill> {
    let own = |id: &str, name: &str, description: &str, text: String| Skill {
        id: id.to_owned(),
        name: name.to_owned(),
        description: Some(description.to_owned()),
        autoinvoke: None,
        file: None,
        text,
    };
    let found = folders(entries, paths, here).into_iter().flat_map(|folder| {
        let read = |file: PathBuf| read(&folder, file);
        files(&folder).into_iter().filter_map(read).collect::<Vec<_>>()
    });
    let built_in = [
        own("opencode", "OpenCode", ABOUT_OPENCODE, include_str!("opencode.md").to_owned()),
        own("report", "Report", ABOUT_REPORT, report(paths)),
    ];
    built_in.into_iter().chain(found).map(|skill| (skill.id.clone(), skill)).collect()
}

/// Where to look, least important first.
pub fn folders(entries: &[Entry], paths: &Paths, here: &Path) -> Vec<PathBuf> {
    // Skills for other agents work here as well.
    let mut folders = vec![];
    for name in [".claude", ".agents"].into_iter().filter(|name| *name != ".claude" || paths.switches.claude_skills) {
        folders.push(paths.home.join(name).join("skills"));
        let levels = if paths.switches.project { usize::MAX } else { 0 };
        let mut above: Vec<_> = here.ancestors().take(levels).filter(|folder| *folder != paths.home).collect();
        above.reverse();
        folders.extend(above.into_iter().map(|folder| folder.join(name).join("skills")));
    }
    for entry in entries {
        if let Entry::Directory { path } = entry {
            folders.extend(["skill", "skills"].map(|name| path.join(name)));
        }
    }
    let named = entries.iter().filter_map(|entry| match entry {
        Entry::Document { info, .. } => info.skills.as_ref(),
        Entry::Directory { .. } => None,
    });
    for name in named.flatten().filter(|name| !name.starts_with("http://") && !name.starts_with("https://")) {
        folders.push(match name.strip_prefix("~/") {
            Some(rest) => paths.home.join(rest),
            None => here.join(name),
        });
    }
    folders
}

/// Folders with a `SKILL.md`, and Markdown files at the top. A skill has no other skills inside.
fn files(root: &Path) -> Vec<PathBuf> {
    let mut found = vec![];
    let mut folders = vec![(root.to_owned(), 0)];
    while let Some((folder, depth)) = folders.pop() {
        let main = folder.join(FILE);
        if main.is_file() {
            found.push(main);
            continue;
        }
        for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
            let (name, path) = (entry.file_name(), entry.path());
            let name = name.to_string_lossy();
            if name.starts_with('.') || IGNORED.contains(&&*name) {
                continue;
            }
            if path.is_dir() {
                if depth < MAX_DEPTH {
                    folders.push((path, depth + 1));
                }
            } else if depth == 0 && name.ends_with(".md") {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

fn read(folder: &Path, file: PathBuf) -> Option<Skill> {
    let content = fs::read_to_string(&file).ok().filter(|content| !content.is_empty())?;
    let Some((head, text)) = markdown::parse::<Head>(&content) else {
        tracing::debug!(file = %file.display(), "left out a skill whose settings do not fit");
        return None;
    };
    let alone = file.parent() == Some(folder) && file.file_name().is_some_and(|name| name != FILE);
    let named_after = if alone { file.file_stem() } else { file.parent().and_then(Path::file_name) };
    let id = named_after?.to_string_lossy().into_owned();
    let autoinvoke = head.metadata.as_ref().and_then(|metadata| yes_or_no(metadata.get("opencode/autoinvoke")?));
    let disabled = head.disable_model_invocation.as_ref().and_then(yes_or_no);
    Some(Skill {
        name: head.name.unwrap_or_else(|| id.clone()),
        id,
        description: head.description,
        autoinvoke: autoinvoke.or(disabled.filter(|disabled| *disabled).map(|_| false)),
        text: text.to_owned(),
        file: Some(file),
    })
}

fn yes_or_no(value: &Value) -> Option<bool> {
    let text = value.as_str().map_or_else(|| value.to_string(), |text| text.trim().to_lowercase());
    match text.as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

fn report(paths: &Paths) -> String {
    let info = nix::sys::utsname::uname().ok();
    let of = |field: fn(&nix::sys::utsname::UtsName) -> &std::ffi::OsStr| {
        info.as_ref().map_or_else(String::new, |info| field(info).to_string_lossy().into_owned())
    };
    let variable = |name: &str| env::var(name).ok().map(|value| format!("{name}={value}"));
    let terminal: Vec<_> = ["TERM_PROGRAM", "TERM", "COLORTERM"].into_iter().filter_map(variable).collect();
    let terminal = match terminal.is_empty() {
        true => "Unavailable: terminal environment variables are not set".to_owned(),
        false => terminal.join(", "),
    };
    let shell = env::var("SHELL").unwrap_or_else(|_| "Unavailable: shell environment variable is not set".to_owned());
    format!(
        "{}\n\n## Runtime Diagnostics Snapshot\n\nThese values were captured when the built-in report skill was \
         registered. Verify them before publishing.\n\n- opencode version: {}\n- install/channel: {}\n- OS: {} {} \
         ({} {})\n- Terminal: {terminal}\n- Shell: {shell}\n- Active plugins: None found in config\n- Log \
         directory: {}",
        include_str!("report.md"),
        env!("CARGO_PKG_VERSION"),
        crate::paths::APP,
        of(nix::sys::utsname::UtsName::sysname),
        of(nix::sys::utsname::UtsName::release),
        env::consts::OS,
        env::consts::ARCH,
        paths.data.join("log").display(),
    )
}

impl Skill {
    /// Whether the model may find it by itself.
    pub fn is_offered(&self) -> bool {
        self.autoinvoke != Some(false)
    }

    /// The folder that relative paths in the skill refer to.
    pub fn folder(&self) -> String {
        match self.file.as_deref().and_then(Path::parent) {
            Some(folder) => folder.to_string_lossy().into_owned(),
            None => format!("skill://{}", self.id),
        }
    }

    /// The skill the way clients see it.
    pub fn shown(&self) -> Value {
        let path = self.file.as_ref().map(|file| file.to_string_lossy().into_owned());
        let mut shown = json!({
            "id": self.id,
            "name": self.name,
            "path": path.unwrap_or_else(|| format!("{}/{FILE}", self.folder())),
            "content": self.text,
        });
        if let Some(description) = &self.description {
            shown["description"] = description.as_str().into();
        }
        if let Some(autoinvoke) = self.autoinvoke {
            shown["autoinvoke"] = autoinvoke.into();
        }
        shown
    }

    /// What the model reads when the skill is loaded.
    pub fn content(&self) -> String {
        let files: String = self.files().iter().map(|file| format!("<file>{}</file>\n", file.display())).collect();
        format!(
            "<skill_content name=\"{name}\">\n# Skill: {name}\n\n{}\n\nBase directory for this skill: {}\nRelative \
             paths in this skill (e.g., scripts/, reference/) are relative to this base directory.\nNote: file list \
             is sampled.\n\n<skill_files>\n{files}</skill_files>\n</skill_content>",
            self.text.trim(),
            self.folder(),
            name = self.name,
        )
    }

    /// Some of the other files in the folder of the skill.
    fn files(&self) -> Vec<PathBuf> {
        let Some(file) = self.file.as_ref().filter(|file| file.ends_with(FILE)) else { return vec![] };
        let Some(folder) = file.parent() else { return vec![] };
        let ignored = Glob::new(&format!("{{{}}}", IGNORED.join(","))).map(|glob| glob.compile_matcher()).ok();
        let kept =
            move |entry: &ignore::DirEntry| !ignored.as_ref().is_some_and(|names| names.is_match(entry.file_name()));
        let walk = WalkBuilder::new(folder).standard_filters(false).filter_entry(kept).build();
        let files = walk.flatten().filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()));
        let mut files: Vec<_> = files.map(ignore::DirEntry::into_path).filter(|path| !path.ends_with(FILE)).collect();
        files.sort();
        files.truncate(MAX_FILES);
        files
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skills_in_a_folder() {
        let root = env::temp_dir().join(crate::id::ascending("oc-slim-skills"));
        for (file, text) in [
            ("single.md", "Text"),
            ("deep/er/SKILL.md", "---\nname: Deeper\ndisable-model-invocation: yes\n---\n\nDig.\n"),
            ("deep/er/docs/a.txt", "a"),
            ("deep/er/docs/SKILL.md", "not one of its own"),
            ("deep/note.md", "not a skill"),
        ] {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let found: Vec<_> = files(&root).into_iter().filter_map(|file| read(&root, file)).collect();
        let short: Vec<_> =
            found.iter().map(|skill| (skill.id.as_str(), skill.name.as_str(), skill.is_offered())).collect();
        assert_eq!(short, [("er", "Deeper", false), ("single", "single", true)]);
        let content = found[0].content();
        assert!(content.contains("# Skill: Deeper\n\nDig.\n\nBase") && content.contains("docs/a.txt</file>"));
        fs::remove_dir_all(root).unwrap();
    }
}
