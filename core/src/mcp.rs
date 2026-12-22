//! Lets AI apps use sofastdm through MCP, the open standard many of them support.
//!
//! The AI app starts `sofastdm.exe --mcp` and exchanges one JSON message per line with it.
//! This process only passes requests to the running app. It can't delete files or change settings.
use crate::bridge;
use serde_json::{json, Value};
use std::io::{BufRead, Write};

const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

fn tools() -> Value {
    let id = json!({ "type": "object", "properties": { "id": { "type": "integer", "description": "The download's id, from download or list_downloads" } }, "required": ["id"] });
    let url = json!({ "type": "string", "description": "An http or https link, or a magnet link when downloading" });
    json!([
        {
            "name": "download", "title": "Download a file",
            "description": "Downloads a file to this PC with sofastdm. Takes a direct link to a file, a video stream (.m3u8 or .mpd), or a magnet link. Returns at once with an id; use list_downloads to follow it. Links to ordinary web pages, such as YouTube pages, don't work.",
            "inputSchema": { "type": "object", "properties": {
                "url": url,
                "name": { "type": "string", "description": "File name to save as. Leave out to use the site's own name" },
                "quality": { "type": "string", "description": "For video streams: a quality from video_qualities, such as 720p. Leave out for the best" }
            }, "required": ["url"] },
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": true }
        },
        {
            "name": "video_qualities", "title": "List a video's qualities",
            "description": "Lists the qualities and approximate sizes of a video stream (.m3u8).",
            "inputSchema": { "type": "object", "properties": { "url": url }, "required": ["url"] },
            "annotations": { "readOnlyHint": true, "openWorldHint": true }
        },
        {
            "name": "list_downloads", "title": "List downloads",
            "description": "Shows every download in sofastdm: id, name, state, progress, speed, and where finished files are.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": true, "openWorldHint": false }
        },
        { "name": "pause_download", "title": "Pause a download", "description": "Pauses a download. It can be resumed later.", "inputSchema": id, "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false } },
        { "name": "resume_download", "title": "Resume a download", "description": "Resumes a paused download, or tries a failed one again.", "inputSchema": id, "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false } }
    ])
}

/// Answers one message, or None if it needs no answer. `call` runs a tool in the app.
pub fn answer(line: &str, call: impl FnOnce(&str, &Value) -> Result<String, String>) -> Option<Value> {
    let Ok(m) = serde_json::from_str::<Value>(line) else {
        return Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "Not valid JSON" } }));
    };
    let id = m.get("id")?.clone();
    let p = &m["params"];
    let result = match m["method"].as_str()? {
        "initialize" => {
            let v = p["protocolVersion"].as_str().filter(|v| VERSIONS.contains(v)).unwrap_or(VERSIONS[0]);
            json!({
                "protocolVersion": v,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "sofastdm", "title": "sofastdm", "version": env!("CARGO_PKG_VERSION") },
                "instructions": "Downloads files to the user's PC with sofastdm, their download manager."
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => {
            let name = p["name"].as_str().unwrap_or("");
            if !tools().as_array().is_some_and(|t| t.iter().any(|t| t["name"] == name)) {
                return Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32602, "message": format!("Unknown tool: {name}") } }));
            }
            let r = call(name, &p["arguments"]);
            json!({ "content": [{ "type": "text", "text": r.as_ref().unwrap_or_else(|e| e) }], "isError": r.is_err() })
        }
        other => return Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("Unknown method: {other}") } })),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

/// Serves one AI app until it closes the connection. `start` opens sofastdm if it isn't running.
pub fn serve(port: u16, rt: &tokio::runtime::Handle, start: impl Fn()) {
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { return };
        if line.trim().is_empty() {
            continue;
        }
        let reply = answer(&line, |tool, args| {
            let body = json!({ "tool": tool, "args": args });
            for n in 0..20 {
                match rt.block_on(bridge::use_tool(port, &body)) {
                    Some(r) => return r,
                    None if n == 0 => start(),
                    None => {}
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            Err("sofastdm could not be reached. Open it on the PC and try again.".into())
        });
        if let Some(r) = reply {
            if writeln!(out, "{r}").and_then(|_| out.flush()).is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaks_the_protocol() {
        let ask = |s: &str| answer(s, |t, a| if a["id"] == 1 { Ok(format!("{t} done")) } else { Err("No such download".into()) });
        let r = ask(r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#).unwrap();
        assert_eq!((r["id"].as_i64(), r["result"]["protocolVersion"].as_str()), (Some(0), Some("2025-03-26")));
        assert!(ask(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
        let r = ask(r#"{"jsonrpc":"2.0","id":"a","method":"tools/list"}"#).unwrap();
        assert_eq!(r["result"]["tools"].as_array().unwrap().len(), 5);
        let r = ask(r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"pause_download","arguments":{"id":1}}}"#).unwrap();
        assert_eq!((r["result"]["isError"].as_bool(), r["result"]["content"][0]["text"].as_str()), (Some(false), Some("pause_download done")));
        let r = ask(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"pause_download","arguments":{"id":9}}}"#).unwrap();
        assert_eq!(r["result"]["isError"], true);
        assert_eq!(ask(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"delete"}}"#).unwrap()["error"]["code"], -32602);
        assert_eq!(ask("nonsense").unwrap()["error"]["code"], -32700);
    }
}
