//! Adds DBGuard to the settings of AI coding tools, and takes it out again.
//!
//! These files belong to the user. A file is changed only if all of it was
//! understood, everything else in it stays as it was, and the old version is
//! kept in DBGuard's own folder. If a file has comments that would be lost, the
//! user gets the lines to paste instead.

use std::{
    io::Write,
    path::{Path, PathBuf},
};

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::{Error, Result};

const NAME: &str = "dbguard";

#[derive(Clone, Copy)]
enum Format {
    /// A JSON object with one entry per server under these keys.
    Json(&'static [&'static str]),
    /// Codex.
    Toml,
}

#[derive(Clone, Copy)]
enum Entry {
    /// `{"command": "..."}`, which nearly every tool uses.
    Plain,
    /// With `"type": "stdio"`.
    Typed,
    /// OpenCode: `{"type": "local", "command": ["..."]}`.
    List,
}

struct Tool {
    id: &'static str,
    name: &'static str,
    /// Any of these in the home folder means that the tool is used here.
    signs: &'static [&'static str],
    file: &'static str,
    format: Format,
    entry: Entry,
    /// What the user has to do afterwards.
    then: &'static str,
}

const RESTART: &str = "Close it completely and open it again.";
const NEW_CHAT: &str = "Start a new session to use it.";
const SERVERS: Format = Format::Json(&["mcpServers"]);

/// Where programs with a window keep their settings, inside the home folder.
#[cfg(target_os = "macos")]
macro_rules! settings {
    ($path:literal) => {
        concat!("Library/Application Support/", $path)
    };
}
#[cfg(windows)]
macro_rules! settings {
    ($path:literal) => {
        concat!("AppData/Roaming/", $path)
    };
}
#[cfg(not(any(target_os = "macos", windows)))]
macro_rules! settings {
    ($path:literal) => {
        concat!(".config/", $path)
    };
}
const ZED: [&str; 2] = if cfg!(windows) {
    ["AppData/Roaming/Zed", "AppData/Roaming/Zed/settings.json"]
} else {
    [".config/zed", ".config/zed/settings.json"]
};
const DEVIN: [&str; 2] = if cfg!(windows) {
    [
        "AppData/Roaming/devin",
        "AppData/Roaming/devin/mcp_config.json",
    ]
} else {
    [".config/devin", ".config/devin/mcp_config.json"]
};

const TOOLS: &[Tool] = &[
    Tool {
        id: "claude-code",
        name: "Claude Code",
        signs: &[".claude.json", ".claude"],
        file: ".claude.json",
        format: SERVERS,
        entry: Entry::Typed,
        then: NEW_CHAT,
    },
    Tool {
        id: "codex",
        name: "Codex",
        signs: &[".codex"],
        file: ".codex/config.toml",
        format: Format::Toml,
        entry: Entry::Plain,
        then: NEW_CHAT,
    },
    Tool {
        id: "cursor",
        name: "Cursor",
        signs: &[".cursor"],
        file: ".cursor/mcp.json",
        format: SERVERS,
        entry: Entry::Plain,
        then: "Open Cursor's settings, then MCP, and turn dbguard on.",
    },
    Tool {
        id: "vscode",
        name: "VS Code",
        signs: &[settings!("Code/User")],
        file: settings!("Code/User/mcp.json"),
        format: Format::Json(&["servers"]),
        entry: Entry::Typed,
        then: "Open the chat in Agent mode and allow dbguard when it asks.",
    },
    Tool {
        id: "claude-desktop",
        name: "Claude Desktop",
        signs: &[settings!("Claude")],
        file: settings!("Claude/claude_desktop_config.json"),
        format: SERVERS,
        entry: Entry::Plain,
        then: RESTART,
    },
    Tool {
        id: "antigravity",
        name: "Antigravity (app and CLI)",
        // Both read the same file.
        signs: &[
            ".gemini/antigravity",
            ".gemini/antigravity-cli",
            ".gemini/config",
        ],
        file: ".gemini/config/mcp_config.json",
        format: SERVERS,
        entry: Entry::Plain,
        then: RESTART,
    },
    Tool {
        id: "devin",
        name: "Devin",
        // It was called Windsurf until June 2026, and its old folder remains.
        signs: &[DEVIN[0], ".codeium/windsurf"],
        file: DEVIN[1],
        format: SERVERS,
        entry: Entry::Plain,
        then: RESTART,
    },
    Tool {
        id: "kiro",
        name: "Kiro",
        signs: &[".kiro"],
        file: ".kiro/settings/mcp.json",
        format: SERVERS,
        entry: Entry::Plain,
        then: "Kiro notices this by itself.",
    },
    Tool {
        id: "gemini",
        // Since June 2026 only for companies. Everybody else has Antigravity.
        name: "Gemini CLI",
        signs: &[".gemini/settings.json", ".gemini/tmp"],
        file: ".gemini/settings.json",
        format: SERVERS,
        entry: Entry::Plain,
        then: NEW_CHAT,
    },
    Tool {
        id: "opencode",
        name: "OpenCode",
        signs: &[".config/opencode"],
        file: ".config/opencode/opencode.json",
        format: Format::Json(&["mcp"]),
        entry: Entry::List,
        then: NEW_CHAT,
    },
    Tool {
        id: "zed",
        name: "Zed",
        signs: &[ZED[0]],
        file: ZED[1],
        format: Format::Json(&["context_servers"]),
        entry: Entry::Plain,
        then: "Zed notices this by itself.",
    },
];

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Off,
    On,
    /// Connected to a DBGuard that is no longer in that place.
    Moved,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Agent {
    pub id: &'static str,
    pub name: &'static str,
    pub installed: bool,
    pub state: State,
    pub file: PathBuf,
    /// Lines for doing it by hand.
    pub lines: String,
    pub then: &'static str,
    /// Why the file cannot be changed automatically, if it cannot.
    pub by_hand: Option<String>,
    /// Whether this tool was told to stay out of DBGuard's folders. Only some
    /// tools have such a setting.
    pub kept_out: Option<bool>,
}

pub struct Agents {
    pub home: PathBuf,
    /// The `dbguard-mcp` program.
    pub program: PathBuf,
    /// Where old versions of changed files are kept.
    pub backups: PathBuf,
    /// Folders that agents should not touch.
    pub private: Vec<PathBuf>,
}

/// A folder as Claude Code's rules name it. Two slashes mean "from the root of
/// the disk", and `C:\Users` is written `/c/Users`.
fn from_root(folder: &str) -> String {
    match folder.split_once(':') {
        Some((drive, rest)) if drive.len() == 1 => {
            let rest = rest.replace('\\', "/");
            format!("//{}{rest}", drive.to_lowercase())
        }
        _ => format!("/{folder}"),
    }
}

fn blocked<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Blocked(message.into()))
}

fn entry(tool: &Tool, program: &str) -> Value {
    match tool.entry {
        Entry::Plain => json!({ "command": program }),
        Entry::Typed => json!({ "type": "stdio", "command": program }),
        Entry::List => json!({ "type": "local", "command": [program] }),
    }
}

/// The program inside an entry.
fn program_of(entry: &Value) -> Option<&str> {
    let command = &entry["command"];
    command.as_str().or_else(|| command.get(0)?.as_str())
}

fn read_json(path: &Path) -> Result<Value> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    if text.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    match serde_json::from_str(&text) {
        Ok(value @ Value::Object(_)) => Ok(value),
        _ => blocked(
            "This file has comments or something else that DBGuard would lose. Add the lines \
             yourself.",
        ),
    }
}

fn read_toml(path: &Path) -> Result<toml_edit::DocumentMut> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    text.parse().map_err(|_| {
        Error::Blocked("This file has a mistake in it. Add the lines yourself.".into())
    })
}

/// OpenCode 2 reads its servers under `mcp`, as before, and under `mcp.servers`,
/// where it writes them itself. DBGuard uses the second only if it is there.
fn place(root: &Value, keys: &'static [&'static str]) -> &'static [&'static str] {
    let new = &root["mcp"]["servers"];
    // In the old layout, `servers` could be the name of a server.
    if keys == ["mcp"] && new.is_object() && !new["type"].is_string() && root["mcp"][NAME].is_null()
    {
        return &["mcp", "servers"];
    }
    keys
}

/// The object under `keys`, made if it is missing.
fn inside<'a>(root: &'a mut Value, keys: &[&str]) -> Result<&'a mut Map<String, Value>> {
    let mut at = root;
    for key in keys {
        let Value::Object(map) = at else {
            return blocked("This file is not built as expected. Add the lines yourself.");
        };
        at = map.entry(*key).or_insert_with(|| Value::Object(Map::new()));
    }
    at.as_object_mut().ok_or_else(|| {
        Error::Blocked("This file is not built as expected. Add the lines yourself.".into())
    })
}

impl Agents {
    fn program(&self) -> String {
        self.program.to_string_lossy().into_owned()
    }

    fn state(&self, tool: &Tool) -> Result<State> {
        let path = self.home.join(tool.file);
        let found = match tool.format {
            Format::Json(keys) => {
                let root = read_json(&path)?;
                let servers = place(&root, keys).iter().fold(&root, |at, key| &at[*key]);
                let entry = &servers[NAME];
                match entry.is_null() {
                    true => None,
                    false => Some(program_of(entry).unwrap_or_default().to_owned()),
                }
            }
            Format::Toml => {
                let root = read_toml(&path)?;
                root.get("mcp_servers")
                    .and_then(|s| s.get(NAME))
                    .map(|entry| {
                        let command = entry.get("command").and_then(|c| c.as_str());
                        command.unwrap_or_default().to_owned()
                    })
            }
        };
        Ok(match found {
            None => State::Off,
            Some(program) if program == self.program() => State::On,
            Some(_) => State::Moved,
        })
    }

    fn lines(&self, tool: &Tool) -> String {
        match tool.format {
            Format::Json(keys) => {
                let mut value = json!({ NAME: entry(tool, &self.program()) });
                for key in keys.iter().rev() {
                    value = json!({ *key: value });
                }
                serde_json::to_string_pretty(&value).unwrap_or_default()
            }
            Format::Toml => format!(
                "[mcp_servers.{NAME}]\ncommand = {}",
                toml_edit::Value::from(self.program())
            ),
        }
    }

    /// Other servers in the agents' settings that open a database themselves,
    /// each with the name of the agent.
    pub fn other_servers(&self) -> Vec<(&'static str, String)> {
        let mut found = Vec::new();
        for tool in TOOLS {
            if let Ok(text) = std::fs::read_to_string(self.home.join(tool.file)) {
                let names = crate::project::database_servers(&text);
                found.extend(names.into_iter().map(|name| (tool.name, name)));
            }
        }
        found
    }

    pub fn list(&self) -> Vec<Agent> {
        TOOLS
            .iter()
            .map(|tool| {
                let state = self.state(tool);
                Agent {
                    id: tool.id,
                    name: tool.name,
                    installed: tool.signs.iter().any(|s| self.home.join(s).exists()),
                    by_hand: state.as_ref().err().map(ToString::to_string),
                    state: state.unwrap_or(State::Off),
                    file: self.home.join(tool.file),
                    lines: self.lines(tool),
                    then: tool.then,
                    kept_out: match tool.id {
                        "claude-code" => self.kept_out().ok(),
                        _ => None,
                    },
                }
            })
            .collect()
    }

    fn tool(id: &str) -> Result<&'static Tool> {
        TOOLS
            .iter()
            .find(|t| t.id == id)
            .ok_or_else(|| Error::NotFound("DBGuard does not know this tool.".into()))
    }

    pub fn connect(&self, id: &str) -> Result<()> {
        if !self.program.is_file() {
            return blocked("The dbguard-mcp program is missing. Install DBGuard again.");
        }
        let tool = Self::tool(id)?;
        self.change(tool, Some(entry(tool, &self.program())))
    }

    pub fn disconnect(&self, id: &str) -> Result<()> {
        self.change(Self::tool(id)?, None)
    }

    fn change(&self, tool: &Tool, new: Option<Value>) -> Result<()> {
        let path = self.home.join(tool.file);
        let text = match tool.format {
            Format::Json(keys) => {
                let mut root = read_json(&path)?;
                let keys = place(&root, keys);
                let servers = inside(&mut root, keys)?;
                match new {
                    // Other settings of the entry, such as a time limit, stay.
                    Some(Value::Object(new)) => match servers.get_mut(NAME) {
                        Some(Value::Object(old)) => old.extend(new),
                        _ => {
                            servers.insert(NAME.into(), Value::Object(new));
                        }
                    },
                    _ => {
                        servers.shift_remove(NAME);
                        // It can be in both places of OpenCode.
                        let keys = place(&root, keys);
                        inside(&mut root, keys)?.shift_remove(NAME);
                    }
                }
                pretty(&root)?
            }
            Format::Toml => {
                let mut root = read_toml(&path)?;
                let table = root
                    .entry("mcp_servers")
                    .or_insert_with(|| {
                        let mut table = toml_edit::Table::new();
                        table.set_implicit(true);
                        toml_edit::Item::Table(table)
                    })
                    .as_table_mut()
                    .ok_or_else(|| {
                        Error::Blocked(
                            "This file is not built as expected. Add the lines yourself.".into(),
                        )
                    })?;
                match new {
                    Some(_) => {
                        let old = table
                            .entry(NAME)
                            .or_insert_with(|| toml_edit::Item::Table(toml_edit::Table::new()));
                        old["command"] = toml_edit::value(self.program());
                    }
                    None => {
                        table.remove(NAME);
                    }
                }
                root.to_string()
            }
        };
        self.write(&path, &text)
    }

    // ---- Rules that keep an agent out of DBGuard's folders ----

    fn rules(&self) -> Vec<String> {
        self.private
            .iter()
            .flat_map(|folder| {
                let folder = from_root(&folder.to_string_lossy());
                [format!("Read({folder}/**)"), format!("Edit({folder}/**)")]
            })
            .collect()
    }

    fn kept_out(&self) -> Result<bool> {
        let root = read_json(&self.home.join(".claude/settings.json"))?;
        let denied = root["permissions"]["deny"].as_array();
        Ok(self
            .rules()
            .iter()
            .all(|rule| denied.is_some_and(|d| d.iter().any(|r| r == rule.as_str()))))
    }

    /// Claude Code only. Its commands in the Terminal can still go around these
    /// rules, so the safety copies stay locked as well.
    pub fn keep_out(&self, on: bool) -> Result<()> {
        let path = self.home.join(".claude/settings.json");
        let mut root = read_json(&path)?;
        let rules = self.rules();
        let denied = inside(&mut root, &["permissions"])?
            .entry("deny")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(|| {
                Error::Blocked("Claude Code's settings are not built as expected.".into())
            })?;
        denied.retain(|r| !rules.iter().any(|rule| r == rule.as_str()));
        if on {
            denied.extend(rules.into_iter().map(Value::String));
        }
        self.write(&path, &pretty(&root)?)
    }

    /// Keeps the old version of a file. Two changes can happen in the same
    /// millisecond, so the second one takes the next free name.
    fn keep(&self, mut at: i64, name: &str, old: &[u8]) -> Result<()> {
        std::fs::create_dir_all(&self.backups)?;
        loop {
            match private(&self.backups.join(format!("{at}-{name}"))) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => at += 1,
                file => return Ok(file?.write_all(old)?),
            }
        }
    }

    /// Replaces a file in one step, and keeps the old one.
    fn write(&self, path: &Path, text: &str) -> Result<()> {
        // A link, as people with a folder of settings use, stays a link.
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        let old = std::fs::read(&path).ok();
        if old.as_deref() == Some(text.as_bytes()) {
            return Ok(());
        }
        let folder = path.parent().unwrap_or(&self.home);
        std::fs::create_dir_all(folder)?;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if let Some(old) = &old {
            self.keep(crate::engine::now(), &name, old)?;
        }
        let new = folder.join(format!(".{name}.dbguard-new"));
        let _ = std::fs::remove_file(&new); // from a crash
        let done = (|| {
            let mut file = private(&new)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            if let Ok(old) = std::fs::metadata(&path) {
                file.set_permissions(old.permissions())?;
            }
            std::fs::rename(&new, &path)
        })();
        if done.is_err() {
            let _ = std::fs::remove_file(&new);
        }
        Ok(done?)
    }
}

fn pretty(value: &Value) -> Result<String> {
    serde_json::to_string_pretty(value)
        .map(|text| text + "\n")
        .map_err(|e| Error::Storage(e.to_string()))
}

/// These files can hold keys of other services, so only the user may read them.
fn private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn agents(home: &Path) -> Agents {
        let program = home.join("DBGuard.app/dbguard-mcp");
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::write(&program, "").unwrap();
        Agents {
            home: home.to_owned(),
            program,
            backups: home.join("backups"),
            private: vec![home.join("DBGuard"), home.join("Safety Copies")],
        }
    }

    #[test]
    fn connects_and_disconnects_every_tool() {
        let home = tempfile::TempDir::new().unwrap();
        let agents = agents(home.path());
        for tool in TOOLS {
            let state = || agents.list().into_iter().find(|a| a.id == tool.id).unwrap();
            assert_eq!(state().state, State::Off);
            agents.connect(tool.id).unwrap();
            assert_eq!(state().state, State::On, "{}", tool.id);
            // Doing it by hand gives the same result.
            let written = fs::read_to_string(home.path().join(tool.file)).unwrap();
            assert_eq!(written.trim(), state().lines.trim(), "{}", tool.id);
            agents.disconnect(tool.id).unwrap();
            assert_eq!(state().state, State::Off);
        }
    }

    #[test]
    fn finds_itself_in_both_layouts_of_opencode() {
        let home = tempfile::TempDir::new().unwrap();
        let agents = agents(home.path());
        let file = home.path().join(".config/opencode/opencode.json");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let state = || {
            let all = agents.list();
            all.into_iter().find(|a| a.id == "opencode").unwrap().state
        };
        let read = || serde_json::from_str::<Value>(&fs::read_to_string(&file).unwrap()).unwrap();
        let other = json!({"type": "local", "command": ["x"]});
        let own = json!({"type": "local", "command": [agents.program()]});

        let new = json!({"mcp": {"servers": {"other": other}}});
        fs::write(&file, new.to_string()).unwrap();
        assert_eq!(state(), State::Off);
        agents.connect("opencode").unwrap();
        assert_eq!(state(), State::On);
        assert_eq!(read()["mcp"]["servers"][NAME], own);
        assert!(read()["mcp"][NAME].is_null());
        agents.disconnect("opencode").unwrap();
        assert_eq!(read(), new);

        let both = json!({"mcp": {NAME: own, "servers": {"other": other, NAME: own}}});
        fs::write(&file, both.to_string()).unwrap();
        assert_eq!(state(), State::On);
        agents.disconnect("opencode").unwrap();
        assert_eq!(read(), new);

        let old = json!({"mcp": {"servers": other}});
        fs::write(&file, old.to_string()).unwrap();
        agents.connect("opencode").unwrap();
        assert_eq!(read()["mcp"][NAME], own);
        assert_eq!(read()["mcp"]["servers"], other);
    }

    #[test]
    fn leaves_everything_else_alone() {
        let home = tempfile::TempDir::new().unwrap();
        let agents = agents(home.path());
        let write = |file: &str, text: &str| {
            let path = home.path().join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let read = |file: &str| fs::read_to_string(home.path().join(file)).unwrap();

        let json = "{\n  \"zebra\": 1,\n  \"mcpServers\": {\n    \"other\": {\n      \
                    \"command\": \"x\",\n      \"env\": {\n        \"KEY\": \"secret\"\n      }\n    \
                    }\n  },\n  \"apple\": 12345678901234567890\n}\n";
        write(".cursor/mcp.json", json);
        agents.connect("cursor").unwrap();
        assert!(read(".cursor/mcp.json").contains("dbguard-mcp"));
        agents.disconnect("cursor").unwrap();
        assert_eq!(read(".cursor/mcp.json"), json);

        let toml = "# my notes\nmodel = \"x\" # keep\n\n[mcp_servers.other]\ncommand = \"y\"\n";
        write(".codex/config.toml", toml);
        agents.connect("codex").unwrap();
        assert!(read(".codex/config.toml").starts_with(toml));
        agents.disconnect("codex").unwrap();
        assert_eq!(read(".codex/config.toml"), toml);

        // Comments would be lost, so this file is not touched.
        let commented = "{\n  // mine\n  \"mcpServers\": {}\n}\n";
        write(".gemini/settings.json", commented);
        assert!(agents.connect("gemini").is_err());
        assert_eq!(read(".gemini/settings.json"), commented);
        let list = agents.list();
        let gemini = list.iter().find(|a| a.id == "gemini").unwrap();
        assert!(gemini.by_hand.is_some());
        write(".kiro/settings/mcp.json", "{\"mcpServers\": []}");
        assert!(agents.connect("kiro").is_err());

        // An old place of the app is noticed, and extra settings survive.
        write(
            DEVIN[1],
            "{\"mcpServers\":{\"dbguard\":{\"command\":\"/old/dbguard-mcp\",\"timeout\":9}}}",
        );
        let state = |id| {
            agents
                .list()
                .into_iter()
                .find(|a| a.id == id)
                .unwrap()
                .state
        };
        assert_eq!(state("devin"), State::Moved);
        agents.connect("devin").unwrap();
        assert_eq!(state("devin"), State::On);
        assert!(read(DEVIN[1]).contains("\"timeout\": 9"));
        // Each changed file was kept.
        assert_eq!(
            fs::read_dir(home.path().join("backups")).unwrap().count(),
            5
        );
    }

    #[test]
    fn keeps_claude_code_out_of_the_private_folders() {
        let home = tempfile::TempDir::new().unwrap();
        let agents = agents(home.path());
        let path = home.path().join(".claude/settings.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{\"permissions\":{\"deny\":[\"Read(./.env)\"]}}").unwrap();
        assert!(!agents.kept_out().unwrap());
        agents.keep_out(true).unwrap();
        agents.keep_out(true).unwrap();
        assert!(agents.kept_out().unwrap());
        let root = read_json(&path).unwrap();
        let denied = root["permissions"]["deny"].as_array().unwrap();
        assert_eq!(denied.len(), 5);
        assert!(denied[1].as_str().unwrap().starts_with("Read(//"));
        agents.keep_out(false).unwrap();
        assert_eq!(
            read_json(&path).unwrap()["permissions"]["deny"],
            json!(["Read(./.env)"])
        );
    }

    #[test]
    fn keeps_both_versions_of_the_same_moment() {
        let home = tempfile::TempDir::new().unwrap();
        let agents = agents(home.path());
        agents.keep(7, "mcp.json", b"first").unwrap();
        agents.keep(7, "mcp.json", b"second").unwrap();
        let read = |name: &str| fs::read_to_string(agents.backups.join(name)).unwrap();
        assert_eq!(read("7-mcp.json"), "first");
        assert_eq!(read("8-mcp.json"), "second");
    }

    #[test]
    fn writes_windows_paths_as_it_shows_them() {
        let home = tempfile::TempDir::new().unwrap();
        let mut agents = agents(home.path());
        agents.program = "C:\\Users\\ann\\dbguard-mcp.exe".into();
        let codex = Agents::tool("codex").unwrap();
        agents
            .change(codex, Some(entry(codex, &agents.program())))
            .unwrap();
        let written = fs::read_to_string(home.path().join(codex.file)).unwrap();
        assert_eq!(written.trim(), agents.lines(codex).trim());
        assert_eq!(agents.state(codex).unwrap(), State::On);
    }

    #[test]
    fn names_folders_as_claude_code_does() {
        assert_eq!(from_root("/Users/ann/DBGuard"), "//Users/ann/DBGuard");
        assert_eq!(
            from_root("C:\\Users\\ann\\DBGuard"),
            "//c/Users/ann/DBGuard"
        );
    }

    #[cfg(unix)]
    #[test]
    fn follows_links_and_keeps_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let home = tempfile::TempDir::new().unwrap();
        let agents = agents(home.path());
        let real = home.path().join("dotfiles.json");
        fs::write(&real, "{}").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        fs::create_dir(home.path().join(".cursor")).unwrap();
        let link = home.path().join(".cursor/mcp.json");
        symlink(&real, &link).unwrap();
        agents.connect("cursor").unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert!(fs::read_to_string(&real).unwrap().contains("dbguard-mcp"));
        assert_eq!(
            fs::metadata(&real).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }
}
