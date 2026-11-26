//! Zed extension that puts byte-level viewing and editing inside the editor.
//!
//! Zed's extension API has no custom-editor surface, so the extension is a thin
//! bridge to the native `hex` engine in `crates/hex-cli`, which does the real
//! work with a memory map and a piece-table overlay. Two entry points:
//!
//! * `/hex <path> [offset] [length]` renders a hex dump into the assistant
//!   panel, reading only the requested window.
//! * the `hex-editor` context server exposes `hex_read`, `hex_search`,
//!   `hex_write`, `hex_insert`, `hex_delete` and `hex_replace` to the agent, so
//!   it can patch bytes at exact offsets instead of guessing at text.

use zed_extension_api as zed;

/// Name of the native engine binary.
const BINARY: &str = "hex";
/// Context server id, matching `extension.toml`.
const CONTEXT_SERVER_ID: &str = "hex-editor";
/// Slash command name, matching `extension.toml`.
const SLASH_COMMAND: &str = "hex";
/// Bytes shown by `/hex` when no length is given.
const DEFAULT_DUMP_BYTES: u64 = 4096;

const INSTALL_INSTRUCTIONS: &str = "\
The Hex Editor extension drives a small native engine called `hex`.

Install it from this repository:

```sh
cargo install --path crates/hex-cli
```

That puts `hex` on your `PATH`. If you would rather keep it elsewhere, set
`HEX_EDITOR_BIN` to its full path, or point the context server at it in your
settings:

```json
{
  \"hex-editor\": {
    \"command\": { \"path\": \"/full/path/to/hex\" }
  }
}
```
";

const SETTINGS_SCHEMA: &str = r#"{
  "type": "object",
  "properties": {
    "command": {
      "type": "object",
      "properties": {
        "path": {
          "type": "string",
          "description": "Full path to the `hex` engine, if it is not on your PATH."
        },
        "arguments": {
          "type": "array",
          "items": { "type": "string" },
          "description": "Extra arguments appended after `mcp`."
        },
        "env": {
          "type": "object",
          "additionalProperties": { "type": "string" }
        }
      }
    }
  }
}"#;

struct HexEditorExtension;

impl HexEditorExtension {
    /// Locates the native engine.
    ///
    /// `HEX_EDITOR_BIN` wins so a checkout can be used without touching `PATH`;
    /// otherwise the binary is looked up on the shell's `PATH`.
    fn resolve_binary(worktree: Option<&zed::Worktree>) -> Result<String, String> {
        if let Some(worktree) = worktree {
            for (key, value) in worktree.shell_env() {
                if key == "HEX_EDITOR_BIN" && !value.trim().is_empty() {
                    return Ok(value);
                }
            }
            if let Some(path) = worktree.which(BINARY) {
                return Ok(path);
            }
        }

        Err(format!(
            "could not find the `{BINARY}` engine on your PATH.\n\
             Build it with `cargo install --path crates/hex-cli`, or set HEX_EDITOR_BIN \
             to its full path."
        ))
    }
}

impl zed::Extension for HexEditorExtension {
    fn new() -> Self {
        Self
    }

    fn run_slash_command(
        &self,
        command: zed::SlashCommand,
        args: Vec<String>,
        worktree: Option<&zed::Worktree>,
    ) -> Result<zed::SlashCommandOutput, String> {
        if command.name != SLASH_COMMAND {
            return Err(format!("unknown slash command {:?}", command.name));
        }

        let worktree = worktree.ok_or("the /hex command needs an open project")?;
        let binary = Self::resolve_binary(Some(worktree))?;

        let mut args = args.into_iter();
        let path = args.next().ok_or("usage: /hex <path> [offset] [length]")?;
        let offset = match args.next() {
            Some(value) => parse_number(&value)?,
            None => 0,
        };
        let length = match args.next() {
            Some(value) => parse_number(&value)?,
            None => DEFAULT_DUMP_BYTES,
        };

        let mut process = zed::process::Command::new(&binary);
        process = process
            .arg("dump")
            .arg(&path)
            .arg("--offset")
            .arg(offset.to_string())
            .arg("--length")
            .arg(length.to_string());

        let output = process.output()?;
        if output.status != Some(0) {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let message = stderr.trim();
            return Err(if message.is_empty() {
                format!("`{binary} dump {path}` failed")
            } else {
                message.to_string()
            });
        }

        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        if text.is_empty() {
            return Err(format!("{path} is empty"));
        }

        let end = text.len() as u32;
        Ok(zed::SlashCommandOutput {
            text,
            sections: vec![zed::SlashCommandOutputSection {
                range: zed::Range { start: 0, end },
                label: format!("hex dump of {path}"),
            }],
        })
    }

    fn context_server_command(
        &mut self,
        context_server_id: &zed::ContextServerId,
        project: &zed::Project,
    ) -> Result<zed::Command, String> {
        if context_server_id.as_ref() != CONTEXT_SERVER_ID {
            return Err(format!("unknown context server {context_server_id}"));
        }

        let settings =
            zed::settings::ContextServerSettings::for_project(CONTEXT_SERVER_ID, project)
                .unwrap_or_default();

        let mut command = BINARY.to_string();
        let mut args = vec!["mcp".to_string()];
        let mut env = Vec::new();

        if let Some(configured) = settings.command {
            if let Some(path) = configured.path {
                command = path;
            }
            if let Some(extra) = configured.arguments {
                args.extend(extra);
            }
            if let Some(vars) = configured.env {
                env.extend(vars);
            }
        }

        Ok(zed::Command { command, args, env })
    }

    fn context_server_configuration(
        &mut self,
        context_server_id: &zed::ContextServerId,
        _project: &zed::Project,
    ) -> Result<Option<zed::ContextServerConfiguration>, String> {
        if context_server_id.as_ref() != CONTEXT_SERVER_ID {
            return Ok(None);
        }

        Ok(Some(zed::ContextServerConfiguration {
            installation_instructions: INSTALL_INSTRUCTIONS.to_string(),
            settings_schema: SETTINGS_SCHEMA.to_string(),
            default_settings: "{}".to_string(),
        }))
    }
}

/// Parses `123`, `0x7b`, `1k`, `4M`, `2G`.
fn parse_number(input: &str) -> Result<u64, String> {
    let text = input.trim().replace('_', "");
    if text.is_empty() {
        return Err("empty number".to_string());
    }

    let (digits, multiplier) = match text.chars().last() {
        Some('k') | Some('K') => (&text[..text.len() - 1], 1024u64),
        Some('m') | Some('M') => (&text[..text.len() - 1], 1024 * 1024),
        Some('g') | Some('G') => (&text[..text.len() - 1], 1024 * 1024 * 1024),
        _ => (text.as_str(), 1),
    };

    let value = match digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => digits.parse::<u64>(),
    }
    .map_err(|_| format!("invalid number {input:?}"))?;

    value
        .checked_mul(multiplier)
        .ok_or_else(|| format!("number too large: {input:?}"))
}

zed::register_extension!(HexEditorExtension);
