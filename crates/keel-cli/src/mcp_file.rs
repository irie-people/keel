//! MCP servers named in a JSON file: a project's `.mcp.json` and the files
//! given with `--mcp-config`, both in the dialect Claude Code reads.

use keel_core::McpServerConfig;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The name of the file a project keeps its servers in.
pub const PROJECT_FILE: &str = ".mcp.json";

/// What one file names.
#[derive(Debug, Default)]
pub struct McpFile {
    pub servers: BTreeMap<String, McpServerConfig>,
    /// Entries that were left out, and why.
    pub notes: Vec<String>,
}

/// Read `path`. A file that is not JSON, or has no table of servers, is an
/// error; one bad entry is a note and the others still count.
pub fn read(path: &Path) -> Result<McpFile, String> {
    let shown = path.display();
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {shown}: {e}"))?;
    let json: Value =
        serde_json::from_str(&text).map_err(|e| format!("{shown} is not JSON: {e}"))?;
    let Some(table) = json.get("mcpServers").and_then(Value::as_object) else {
        return Err(format!("{shown} has no \"mcpServers\" table"));
    };
    // A program named by a relative path, and a server that names no folder,
    // start from where the file lies, wherever the session was started.
    let folder = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| keel_core::util::real(p).to_string_lossy().into_owned());
    let mut file = McpFile::default();
    for (name, entry) in table {
        match serde_json::from_value::<McpServerConfig>(entry.clone()) {
            Ok(mut server) => {
                if server.command.is_some() && server.cwd.is_none() {
                    server.cwd = folder.clone();
                }
                file.servers.insert(name.clone(), server);
            }
            Err(e) => file
                .notes
                .push(format!("{shown}: the server {name} is left out: {e}")),
        }
    }
    Ok(file)
}

/// The nearest `.mcp.json` from `project` upward, the home folder's own aside.
pub fn project_file(project: &Path, home: &Path) -> Option<PathBuf> {
    project
        .ancestors()
        .filter(|dir| *dir != home)
        .map(|dir| dir.join(PROJECT_FILE))
        .find(|file| file.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_names_its_servers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROJECT_FILE);
        std::fs::write(
            &path,
            r#"{"mcpServers": {
                "files": {"command": "./serve", "args": ["--stdio"], "env": {"A": "1"}},
                "docs": {"type": "http", "url": "https://example.com/mcp"},
                "there": {"command": "serve", "cwd": "/home/alice/tools"}
            }}"#,
        )
        .unwrap();
        let file = read(&path).unwrap();
        assert!(file.notes.is_empty());
        assert_eq!(file.servers.len(), 3);
        let files = &file.servers["files"];
        assert_eq!(files.command.as_deref(), Some("./serve"));
        assert_eq!(files.args, ["--stdio"]);
        let folder = keel_core::util::real(dir.path());
        assert_eq!(files.cwd.as_deref(), folder.to_str());
        assert_eq!(file.servers["docs"].cwd, None);
        assert_eq!(
            file.servers["there"].cwd.as_deref(),
            Some("/home/alice/tools")
        );
    }

    #[test]
    fn one_bad_entry_does_not_lose_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("servers.json");
        std::fs::write(
            &path,
            r#"{"mcpServers": {"bad": {"args": "not a list"}, "good": {"command": "serve"}}}"#,
        )
        .unwrap();
        let file = read(&path).unwrap();
        assert_eq!(file.servers.keys().collect::<Vec<_>>(), ["good"]);
        assert_eq!(file.notes.len(), 1);
        assert!(file.notes[0].contains("the server bad is left out"));
    }

    #[test]
    fn a_file_without_the_table_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("servers.json");
        std::fs::write(&path, r#"{"servers": {}}"#).unwrap();
        assert!(read(&path).unwrap_err().contains("no \"mcpServers\" table"));
        std::fs::write(&path, "not json").unwrap();
        assert!(read(&path).unwrap_err().contains("is not JSON"));
        assert!(
            read(&dir.path().join("missing.json"))
                .unwrap_err()
                .contains("cannot read")
        );
    }

    #[test]
    fn the_nearest_project_file_is_found_but_not_the_home_folders() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().join("work/app");
        let sub = project.join("src/deep");
        std::fs::create_dir_all(&sub).unwrap();
        assert_eq!(project_file(&sub, home.path()), None);
        std::fs::write(home.path().join(PROJECT_FILE), "{}").unwrap();
        assert_eq!(project_file(&sub, home.path()), None);
        std::fs::write(project.join(PROJECT_FILE), "{}").unwrap();
        assert_eq!(
            project_file(&sub, home.path()),
            Some(project.join(PROJECT_FILE))
        );
    }
}
