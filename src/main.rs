use serde_json::{json, Value};
use std::env;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const PROTOCOL_VERSION: &str = "2024-11-05";
const UPSTREAM_PROTOCOL_VERSION: &str = "2025-11-25";
const CALL_TIMEOUT: Duration = Duration::from_secs(15);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const DETACHED_PROCESS: u32 = 0x0000_0008;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

#[cfg(windows)]
const DEFAULT_EXE_NAME: &str = "mimageviewer.exe";
#[cfg(not(windows))]
const DEFAULT_EXE_NAME: &str = "mimageviewer";

#[cfg(windows)]
const DEFAULT_MCP_EXE_NAME: &str = "mimageviewer-mcp.exe";
#[cfg(not(windows))]
const DEFAULT_MCP_EXE_NAME: &str = "mimageviewer-mcp";

// Verified against mImageViewer v6.11.0 src/folder_tree.rs (SUPPORTED_EXTENSIONS, 40 total)
// and src/raw_format.rs (RAW_EXTENSIONS, 23 total).
const IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "webp", "bmp", "gif", "heic", "heif", "avif", "jxl", "tiff", "tif",
    "dng", "cr2", "cr3", "nef", "nrw", "arw", "srf", "sr2", "raf", "orf", "rw2", "pef", "ptx",
    "rwl", "iiq", "crw", "srw", "3fr", "erf", "kdc", "dcr", "mrw", "mos", "psd", "psb", "clip",
    "kra", "ora",
];

const RAW_EXTENSIONS: &[&str] = &[
    "dng", "cr2", "cr3", "nef", "nrw", "arw", "srf", "sr2", "raf", "orf", "rw2", "pef", "ptx",
    "rwl", "iiq", "crw", "srw", "3fr", "erf", "kdc", "dcr", "mrw", "mos",
];

// Verified against mImageViewer src/folder_tree.rs (SUPPORTED_VIDEO_EXTENSIONS, 7 total).
const VIDEO_EXTENSIONS: &[&str] = &["mpg", "mpeg", "mp4", "avi", "mov", "mkv", "wmv"];

struct ViewerPaths {
    exe: PathBuf,
    mcp_exe: PathBuf,
    data_dir: PathBuf,
    avcodec_dll: PathBuf,
}

fn non_empty_env(name: &str) -> Option<PathBuf> {
    env::var_os(name).and_then(|v| {
        let s = v.to_string_lossy();
        if s.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(v))
        }
    })
}

fn find_in_path(binary: &Path) -> Option<PathBuf> {
    let file_name = binary.file_name()?;
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(file_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn resolve_existing_file(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    if path.components().count() == 1 {
        return find_in_path(path);
    }
    None
}

fn resolve_paths() -> ViewerPaths {
    let exe = if let Some(explicit) = non_empty_env("JOONS_MIMAGEVIEWER_EXE") {
        explicit
    } else {
        #[cfg(windows)]
        {
            let default = env::var_os("LOCALAPPDATA").map(|local| {
                PathBuf::from(local)
                    .join("Programs")
                    .join("RustViewers")
                    .join("mImageViewer")
                    .join(DEFAULT_EXE_NAME)
            });
            match default {
                Some(p) if p.is_file() => p,
                _ => find_in_path(Path::new(DEFAULT_EXE_NAME))
                    .unwrap_or_else(|| PathBuf::from(DEFAULT_EXE_NAME)),
            }
        }
        #[cfg(not(windows))]
        {
            find_in_path(Path::new(DEFAULT_EXE_NAME))
                .unwrap_or_else(|| PathBuf::from(DEFAULT_EXE_NAME))
        }
    };

    let base_dir = resolve_existing_file(&exe)
        .unwrap_or_else(|| exe.clone())
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf);

    let mcp_exe = non_empty_env("JOONS_MIMAGEVIEWER_MCP_EXE").unwrap_or_else(|| match &base_dir {
        Some(dir) => dir.join(DEFAULT_MCP_EXE_NAME),
        None => PathBuf::from(DEFAULT_MCP_EXE_NAME),
    });

    let data_dir = non_empty_env("JOONS_MIMAGEVIEWER_DATA_DIR").unwrap_or_else(|| match &base_dir {
        Some(dir) => dir.join("data"),
        None => PathBuf::from("data"),
    });

    let avcodec_dll = match &base_dir {
        Some(dir) => dir.join("avcodec-61.dll"),
        None => PathBuf::from("avcodec-61.dll"),
    };

    ViewerPaths {
        exe,
        mcp_exe,
        data_dir,
        avcodec_dll,
    }
}

fn executed_on() -> String {
    env::var("JOONS_PC_NAME")
        .or_else(|_| env::var("COMPUTERNAME"))
        .or_else(|_| env::var("HOSTNAME"))
        .unwrap_or_else(|_| "local".into())
}

fn read_only_annotations() -> Value {
    json!({
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
    })
}

fn action_annotations() -> Value {
    json!({
        "readOnlyHint": false,
        "destructiveHint": false,
        "idempotentHint": false,
        "openWorldHint": false
    })
}

fn catalog() -> Value {
    json!([
        {
            "name": "viewer.status",
            "description": "Check whether mimageviewer.exe, mimageviewer-mcp.exe, data_dir, and avcodec-61.dll exist, with an optional running process check.",
            "annotations": read_only_annotations(),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "check_running": {
                        "type": "boolean",
                        "description": "When true, also check if mimageviewer.exe is currently running (default: false)."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "viewer.open",
            "description": "Open a file or folder in mImageViewer by spawning mimageviewer.exe detached without blocking.",
            "annotations": action_annotations(),
            "inputSchema": {
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Existing file or folder path to open in mImageViewer."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "viewer.extensions",
            "description": "Return supported image/RAW and video file extensions recognized by mImageViewer.",
            "annotations": read_only_annotations(),
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "viewer.mcp_list",
            "description": "Spawn mimageviewer-mcp.exe over stdio and return its native MCP tools/list response.",
            "annotations": read_only_annotations(),
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "viewer.mcp_call",
            "description": "Relay a native MCP tools/call request transparently to mimageviewer-mcp.exe over stdio.",
            "annotations": action_annotations(),
            "inputSchema": {
                "type": "object",
                "required": ["tool"],
                "properties": {
                    "tool": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Upstream mimageviewer-mcp tool name."
                    },
                    "arguments": {
                        "type": "object",
                        "description": "Optional arguments object forwarded verbatim to the upstream tool."
                    }
                },
                "additionalProperties": false
            }
        }
    ])
}

fn check_process_running(exe: &Path) -> Option<bool> {
    let image_name = exe.file_name()?.to_string_lossy().to_string();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let output = Command::new("tasklist")
            .args(["/FI", &format!("IMAGENAME eq {image_name}"), "/FO", "CSV", "/NH"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let needle = format!("\"{}\"", image_name.to_ascii_lowercase());
        let stdout = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
        Some(stdout.lines().any(|line| line.starts_with(&needle)))
    }
    #[cfg(not(windows))]
    {
        let output = Command::new("pgrep")
            .args(["-x", &image_name])
            .output()
            .ok()?;
        Some(output.status.success())
    }
}

fn status_for(paths: &ViewerPaths, check_running: bool) -> Value {
    let exe_resolved = resolve_existing_file(&paths.exe);
    let mcp_resolved = resolve_existing_file(&paths.mcp_exe);
    let data_exists = paths.data_dir.is_dir();
    let avcodec_exists = paths.avcodec_dll.is_file();
    let running = if check_running {
        check_process_running(&paths.exe)
    } else {
        None
    };

    json!({
        "ok": true,
        "executed_on": executed_on(),
        "exe": {
            "path": exe_resolved.as_deref().unwrap_or(&paths.exe).to_string_lossy(),
            "exists": exe_resolved.is_some()
        },
        "mcp_exe": {
            "path": mcp_resolved.as_deref().unwrap_or(&paths.mcp_exe).to_string_lossy(),
            "exists": mcp_resolved.is_some()
        },
        "data_dir": {
            "path": paths.data_dir.to_string_lossy(),
            "exists": data_exists
        },
        "avcodec_61_dll": {
            "path": paths.avcodec_dll.to_string_lossy(),
            "exists": avcodec_exists
        },
        "running": running
    })
}

fn extensions_payload() -> Value {
    json!({
        "ok": true,
        "executed_on": executed_on(),
        "image_extensions": IMAGE_EXTENSIONS,
        "image_count": IMAGE_EXTENSIONS.len(),
        "raw_extensions": RAW_EXTENSIONS,
        "raw_count": RAW_EXTENSIONS.len(),
        "video_extensions": VIDEO_EXTENSIONS,
        "video_count": VIDEO_EXTENSIONS.len(),
        "source": "mImageViewer src/folder_tree.rs & src/raw_format.rs"
    })
}

fn open_path(paths: &ViewerPaths, raw_path: &str) -> Result<Value, (&'static str, String)> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err((
            "INVALID_ARGUMENTS",
            "path must be a non-empty string".into(),
        ));
    }
    let target = Path::new(trimmed);
    if !target.exists() {
        return Err(("PATH_NOT_FOUND", format!("path does not exist: {trimmed}")));
    }
    let exe = resolve_existing_file(&paths.exe).ok_or_else(|| {
        (
            "VIEWER_NOT_FOUND",
            format!("mimageviewer executable not found: {}", paths.exe.display()),
        )
    })?;

    let mut cmd = Command::new(&exe);
    cmd.arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }

    let child = cmd
        .spawn()
        .map_err(|e| ("SPAWN_FAILED", format!("failed to launch mimageviewer: {e}")))?;

    Ok(json!({
        "ok": true,
        "executed_on": executed_on(),
        "exe": exe.to_string_lossy(),
        "path": target.to_string_lossy(),
        "pid": child.id()
    }))
}

fn wait_for_id(
    rx: &mpsc::Receiver<io::Result<String>>,
    expected_id: u64,
    deadline: Instant,
    stderr_rx: &mpsc::Receiver<String>,
) -> Result<Value, (&'static str, String)> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err((
                "UPSTREAM_TIMEOUT",
                "timed out waiting for response from mimageviewer-mcp".into(),
            ));
        }
        match rx.recv_timeout(remaining) {
            Ok(Ok(line)) => {
                let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                    continue;
                };
                if v.get("id").and_then(Value::as_u64) == Some(expected_id) {
                    if let Some(err) = v.get("error") {
                        return Err(("UPSTREAM_MCP_ERROR", err.to_string()));
                    }
                    return Ok(v.get("result").cloned().unwrap_or(Value::Null));
                }
            }
            Ok(Err(e)) => {
                return Err((
                    "UPSTREAM_IO_ERROR",
                    format!("failed reading mimageviewer-mcp stdout: {e}"),
                ));
            }
            Err(_) => {
                let stderr = stderr_rx.try_recv().unwrap_or_default();
                let detail = stderr.trim();
                let msg = if detail.is_empty() {
                    "mimageviewer-mcp exited before returning a response".into()
                } else {
                    format!("mimageviewer-mcp exited before returning a response: {detail}")
                };
                return Err(("UPSTREAM_PROTOCOL_ERROR", msg));
            }
        }
    }
}

fn call_upstream_mcp(
    paths: &ViewerPaths,
    method: &str,
    params: Value,
) -> Result<Value, (&'static str, String)> {
    let mcp_exe = resolve_existing_file(&paths.mcp_exe).ok_or_else(|| {
        (
            "MCP_EXE_NOT_FOUND",
            format!(
                "mimageviewer-mcp executable not found: {}",
                paths.mcp_exe.display()
            ),
        )
    })?;

    let mut cmd = Command::new(&mcp_exe);
    cmd.arg("--data-dir")
        .arg(&paths.data_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| ("SPAWN_FAILED", format!("failed to launch mimageviewer-mcp: {e}")))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| ("IO_ERROR", "failed to open mimageviewer-mcp stdin".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ("IO_ERROR", "failed to open mimageviewer-mcp stdout".into()))?;
    let stderr = child.stderr.take();

    let (line_tx, line_rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if line_tx.send(line).is_err() {
                break;
            }
        }
    });

    let (stderr_tx, stderr_rx) = mpsc::channel();
    if let Some(err_stream) = stderr {
        thread::spawn(move || {
            let mut buf = String::new();
            let _ = io::Read::read_to_string(&mut BufReader::new(err_stream), &mut buf);
            let _ = stderr_tx.send(buf);
        });
    }

    let deadline = Instant::now() + CALL_TIMEOUT;
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": UPSTREAM_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": "joons-mimageviewer",
                "version": env!("CARGO_PKG_VERSION")
            }
        }
    });

    let result = (|| {
        writeln!(stdin, "{init_req}")
            .and_then(|_| stdin.flush())
            .map_err(|e| ("UPSTREAM_IO_ERROR", format!("failed sending initialize: {e}")))?;

        let _ = wait_for_id(&line_rx, 1, deadline, &stderr_rx)?;

        let initialized = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        let req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": method,
            "params": params
        });
        writeln!(stdin, "{initialized}")
            .and_then(|_| writeln!(stdin, "{req}"))
            .and_then(|_| stdin.flush())
            .map_err(|e| ("UPSTREAM_IO_ERROR", format!("failed sending {method}: {e}")))?;

        wait_for_id(&line_rx, 2, deadline, &stderr_rx)
    })();

    // Drop stdin first so mimageviewer-mcp exits cleanly on EOF.
    drop(stdin);
    let reap_deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < reap_deadline => {
                thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }

    result
}

fn dispatch(name: &str, args: &Value) -> Value {
    let host = executed_on();
    let wrap_err = |code: &str, msg: String| {
        json!({
            "ok": false,
            "executed_on": host,
            "tool": name,
            "error_code": code,
            "message": msg
        })
    };

    match name {
        "viewer.status" => {
            let paths = resolve_paths();
            let check_running = args
                .get("check_running")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            status_for(&paths, check_running)
        }
        "viewer.extensions" => extensions_payload(),
        "viewer.open" => {
            let Some(path) = args.get("path").and_then(Value::as_str) else {
                return wrap_err("INVALID_ARGUMENTS", "path must be a non-empty string".into());
            };
            let paths = resolve_paths();
            match open_path(&paths, path) {
                Ok(res) => res,
                Err((code, msg)) => wrap_err(code, msg),
            }
        }
        "viewer.mcp_list" => {
            let paths = resolve_paths();
            match call_upstream_mcp(&paths, "tools/list", json!({})) {
                Ok(res) => json!({
                    "ok": true,
                    "executed_on": host,
                    "upstream": res
                }),
                Err((code, msg)) => wrap_err(code, msg),
            }
        }
        "viewer.mcp_call" => {
            let Some(tool) = args
                .get("tool")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            else {
                return wrap_err("INVALID_ARGUMENTS", "tool must be a non-empty string".into());
            };
            let forward_args = match args.get("arguments") {
                Some(v) if v.is_object() => v.clone(),
                None | Some(Value::Null) => json!({}),
                Some(_) => {
                    return wrap_err(
                        "INVALID_ARGUMENTS",
                        "arguments must be an object when provided".into(),
                    );
                }
            };
            let paths = resolve_paths();
            match call_upstream_mcp(
                &paths,
                "tools/call",
                json!({ "name": tool, "arguments": forward_args }),
            ) {
                Ok(res) => format_upstream_call_result(&host, res),
                Err((code, msg)) => wrap_err(code, msg),
            }
        }
        _ => wrap_err("UNKNOWN_TOOL", format!("unknown tool: {name}")),
    }
}

fn format_upstream_call_result(host: &str, res: Value) -> Value {
    let upstream_is_err = res.get("isError").and_then(Value::as_bool).unwrap_or(false);
    if upstream_is_err {
        json!({
            "ok": false,
            "error_code": "UPSTREAM_TOOL_ERROR",
            "executed_on": host,
            "upstream": res
        })
    } else {
        json!({
            "ok": true,
            "executed_on": host,
            "upstream": res
        })
    }
}

fn handle_request(req: &Value) -> Option<Value> {
    let id = req.get("id")?.clone();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let result = match method {
        "initialize" => json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": { "tools": {} },
            "serverInfo": {
                "name": "joons-mimageviewer",
                "version": env!("CARGO_PKG_VERSION")
            }
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": catalog() }),
        "tools/call" => {
            let params = req.get("params").unwrap_or(&Value::Null);
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let payload = dispatch(name, &args);
            let is_err = payload.get("ok") == Some(&json!(false));
            json!({
                "content": [{ "type": "text", "text": payload.to_string() }],
                "structuredContent": payload,
                "isError": is_err
            })
        }
        _ => {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": -32601,
                    "message": format!("method not found: {method}")
                }
            }));
        }
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn main() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if let Some(resp) = handle_request(&req) {
            let _ = writeln!(stdout, "{resp}");
            let _ = stdout.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn schema_has_combinator(value: &Value) -> bool {
        match value {
            Value::Object(map) => {
                map.contains_key("anyOf")
                    || map.contains_key("oneOf")
                    || map.values().any(schema_has_combinator)
            }
            Value::Array(items) => items.iter().any(schema_has_combinator),
            _ => false,
        }
    }

    #[test]
    fn catalog_defines_five_valid_tools() {
        let tools = catalog();
        let arr = tools.as_array().expect("catalog must be an array");
        assert_eq!(arr.len(), 5);

        let names: Vec<&str> = arr
            .iter()
            .map(|t| t["name"].as_str().expect("tool name"))
            .collect();
        assert_eq!(
            names,
            vec![
                "viewer.status",
                "viewer.open",
                "viewer.extensions",
                "viewer.mcp_list",
                "viewer.mcp_call"
            ]
        );

        for tool in arr {
            assert!(tool["annotations"].is_object());
            assert!(tool["inputSchema"].is_object());
            assert!(!schema_has_combinator(&tool["inputSchema"]));
        }

        assert_eq!(arr[0]["annotations"]["readOnlyHint"], true);
        assert_eq!(arr[1]["annotations"]["readOnlyHint"], false);
        assert_eq!(arr[2]["annotations"]["readOnlyHint"], true);
        assert_eq!(arr[3]["annotations"]["readOnlyHint"], true);
        assert_eq!(arr[4]["annotations"]["readOnlyHint"], false);
    }

    #[test]
    fn viewer_extensions_returns_verified_lists() {
        let res = dispatch("viewer.extensions", &json!({}));
        assert_eq!(res["ok"], true);
        assert_eq!(res["image_count"], 40);
        assert_eq!(res["raw_count"], 23);
        assert_eq!(res["video_count"], 7);

        let images = res["image_extensions"].as_array().unwrap();
        let raw = res["raw_extensions"].as_array().unwrap();
        let videos = res["video_extensions"].as_array().unwrap();
        assert_eq!(images.len(), 40);
        assert_eq!(raw.len(), 23);
        assert_eq!(videos.len(), 7);
        assert!(images.iter().any(|v| v == "jpg"));
        assert!(images.iter().any(|v| v == "dng"));
        assert!(videos.iter().any(|v| v == "mp4"));
        assert!(videos.iter().any(|v| v == "mkv"));
    }

    #[test]
    fn jsonrpc_handles_initialize_notification_ping_and_tools_list() {
        let init = handle_request(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {}
        }))
        .expect("initialize response");
        assert_eq!(init["jsonrpc"], "2.0");
        assert_eq!(init["id"], 1);
        assert_eq!(init["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(init["result"]["serverInfo"]["name"], "joons-mimageviewer");

        let notif = handle_request(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }));
        assert!(notif.is_none());

        let ping = handle_request(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "ping"
        }))
        .expect("ping response");
        assert_eq!(ping["result"], json!({}));

        let list = handle_request(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/list"
        }))
        .expect("tools/list response");
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 5);

        let unknown = handle_request(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "does/not/exist"
        }))
        .expect("error response");
        assert_eq!(unknown["error"]["code"], -32601);
    }

    #[test]
    fn validation_rejects_invalid_open_and_mcp_call_args() {
        let missing_path = dispatch("viewer.open", &json!({}));
        assert_eq!(missing_path["ok"], false);
        assert_eq!(missing_path["error_code"], "INVALID_ARGUMENTS");

        let nonexistent = dispatch(
            "viewer.open",
            &json!({ "path": "definitely-missing-file-123456.png" }),
        );
        assert_eq!(nonexistent["ok"], false);
        assert_eq!(nonexistent["error_code"], "PATH_NOT_FOUND");

        let missing_tool = dispatch("viewer.mcp_call", &json!({ "tool": "  " }));
        assert_eq!(missing_tool["ok"], false);
        assert_eq!(missing_tool["error_code"], "INVALID_ARGUMENTS");

        let bad_args = dispatch(
            "viewer.mcp_call",
            &json!({ "tool": "search_help", "arguments": "not-an-object" }),
        );
        assert_eq!(bad_args["ok"], false);
        assert_eq!(bad_args["error_code"], "INVALID_ARGUMENTS");
    }

    #[test]
    fn status_reports_component_existence() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = env::temp_dir().join(format!("joons-miv-test-{stamp}"));
        let data_dir = root.join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let exe = root.join(DEFAULT_EXE_NAME);
        let mcp = root.join(DEFAULT_MCP_EXE_NAME);
        let avcodec = root.join("avcodec-61.dll");
        fs::write(&exe, b"").unwrap();
        fs::write(&avcodec, b"").unwrap();

        let paths = ViewerPaths {
            exe,
            mcp_exe: mcp,
            data_dir,
            avcodec_dll: avcodec,
        };
        let status = status_for(&paths, false);
        assert_eq!(status["ok"], true);
        assert_eq!(status["exe"]["exists"], true);
        assert_eq!(status["mcp_exe"]["exists"], false);
        assert_eq!(status["data_dir"]["exists"], true);
        assert_eq!(status["avcodec_61_dll"]["exists"], true);
        assert!(status["running"].is_null());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn upstream_is_error_propagates_to_outer_failure() {
        let ok_res = format_upstream_call_result(
            "TEST-HOST",
            json!({ "content": [{ "type": "text", "text": "ok" }], "isError": false }),
        );
        assert_eq!(ok_res["ok"], true);
        assert!(ok_res.get("error_code").is_none());

        let err_res = format_upstream_call_result(
            "TEST-HOST",
            json!({ "content": [{ "type": "text", "text": "denied" }], "isError": true }),
        );
        assert_eq!(err_res["ok"], false);
        assert_eq!(err_res["error_code"], "UPSTREAM_TOOL_ERROR");
        assert_eq!(err_res["upstream"]["isError"], true);
    }
}
