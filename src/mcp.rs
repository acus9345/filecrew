//! Stdio MCP server (JSON-RPC 2.0, one message per line).

use crate::{DoOpts, SeeOpts};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::path::PathBuf;

const SEE_DESC: &str = "Read a .docx/.xlsx/.pptx/.odt/.ods/.odp/.pdf (also .docm/.xlsm/.pptm) as a compact tree with refs; pass ref to zoom. \
Refs: p3, t1.r2.c3 (docx, odt); s1, s1.B3, Sales!B3 (xlsx, ods); sl2, sl2.sh3, sl2.notes (pptx, odp); f1 or field name, pg2 page text, pg2:pg5, pg2.l30:pg5 (pdf).";
const DO_DESC: &str = "Edit by ref in one batch (ops separated by ;); saves atomically, untouched bytes kept. Replies with the changes; a long list is cut, but every change is saved (do not re-run it to see the rest; full: true with dry: true on the unedited file lists them all).\n\
docx, odt: replace p3 'text'; set t1.r2.c3 'text'; sub p3|* 'old' 'new'; insert [before] p3 'text' [Title|h1|Style]; delete p3; style p3 Heading2 (odt: h2 only).\n\
xlsx, ods: set s1.B3 42|'text'|=SUM(B1:B2)|TRUE; clear s1.B3. 41% and 2025-11-30 only in cells formatted for them (an unstyled cell borrows the format of the date/percent cell above it, and the reply says so). After an edit, xlsx see marks formula results with ? (recalculated on open).\n\
pptx, odp: replace|set sl2.sh2 'text'; sub sl2.sh2|sl2|sl2.notes|* 'old' 'new'; insert [before] sl2.sh2.p1 'text'; delete sl2.sh2.p2.\n\
pdf: set f1 'text'; set f3 on|off; set f5 pro (radio, choice; case-insensitive except editable combos); clear f1. Page text: sub pg1|pg1.l4 'old' 'new' changes text in place (inside one drawn piece, with characters its font has; nothing is re-flowed); text can't be added or removed otherwise.";

const NEW_DESC: &str = "Create a blank .docx/.xlsx/.pptx/.odt/.ods/.odp and run ops on it (same ops as filecrew_do). Never overwrites. \
A new docx/odt has one empty paragraph p1; xlsx/ods one sheet s1; pptx/odp one slide with an empty title sl1.sh1 and subtitle sl1.sh2. Without ops the reply is the new file's tree.";

fn tools() -> Value {
    json!({ "tools": [
        { "name": "filecrew_see", "description": SEE_DESC, "inputSchema": {
            "type": "object", "required": ["path"], "properties": {
                "path": { "type": "string" },
                "ref": { "type": "string" },
                "budget": { "type": "integer", "description": "max chars (default 4000)" },
                "full": { "type": "boolean" } } } },
        { "name": "filecrew_do", "description": DO_DESC, "inputSchema": {
            "type": "object", "required": ["path", "ops"], "properties": {
                "path": { "type": "string" },
                "ops": { "type": "string" },
                "dry": { "type": "boolean", "description": "preview, don't save" },
                "out": { "type": "string", "description": "save to this path instead" },
                "full": { "type": "boolean", "description": "list every change (default: the list is cut at 4000 chars; cut changes are still saved, so do not re-run the batch to see them; to list them, run it with dry and full on the unedited file first, or with out so the original stays unedited)" } } } },
        { "name": "filecrew_new", "description": NEW_DESC, "inputSchema": {
            "type": "object", "required": ["path"], "properties": {
                "path": { "type": "string" },
                "ops": { "type": "string" } } } }
    ]})
}

fn call(name: &str, args: &Value) -> Result<String, String> {
    let path = args.get("path").and_then(Value::as_str).ok_or("missing 'path'")?;
    let path = PathBuf::from(path);
    match name {
        "filecrew_see" => {
            let opts = SeeOpts {
                focus: args.get("ref").and_then(Value::as_str).map(str::to_string),
                budget: args.get("budget").and_then(Value::as_u64).map(|b| b as usize).unwrap_or(crate::DEFAULT_BUDGET),
                full: args.get("full").and_then(Value::as_bool).unwrap_or(false),
            };
            crate::see(&path, &opts).map_err(|e| format!("{e:#}"))
        }
        "filecrew_do" => {
            let ops = args.get("ops").and_then(Value::as_str).ok_or("missing 'ops'")?;
            let opts = DoOpts {
                dry: args.get("dry").and_then(Value::as_bool).unwrap_or(false),
                out: args.get("out").and_then(Value::as_str).map(PathBuf::from),
            };
            let run = if args.get("full").and_then(Value::as_bool).unwrap_or(false) { crate::run_do_full } else { crate::run_do };
            run(&path, ops, &opts).map_err(|e| format!("{e:#}"))
        }
        "filecrew_new" => {
            let ops = args.get("ops").and_then(Value::as_str);
            crate::new_file(&path, ops, crate::DEFAULT_BUDGET).map_err(|e| format!("{e:#}"))
        }
        _ => Err(format!("unknown tool {name}")),
    }
}

pub fn handle(msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let result = match method {
        "initialize" => {
            let ver = msg
                .pointer("/params/protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2025-06-18");
            json!({
                "protocolVersion": ver,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "filecrew", "version": env!("CARGO_PKG_VERSION") }
            })
        }
        "ping" => json!({}),
        "tools/list" => tools(),
        "tools/call" => {
            let name = msg.pointer("/params/name").and_then(Value::as_str).unwrap_or("");
            let args = msg.pointer("/params/arguments").cloned().unwrap_or(json!({}));
            match call(name, &args) {
                Ok(text) => json!({ "content": [{ "type": "text", "text": text }] }),
                Err(e) => json!({ "content": [{ "type": "text", "text": e }], "isError": true }),
            }
        }
        _ => {
            id.as_ref()?;
            return Some(json!({ "jsonrpc": "2.0", "id": id,
                "error": { "code": -32601, "message": format!("method not found: {method}") } }));
        }
    };
    let id = id?; // notifications get no reply
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

pub fn serve() -> anyhow::Result<()> {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handle(&msg),
            Err(e) => Some(json!({ "jsonrpc": "2.0", "id": null,
                "error": { "code": -32700, "message": format!("parse error: {e}") } })),
        };
        if let Some(r) = reply {
            writeln!(stdout, "{r}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protocol() {
        let r = handle(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}})).unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert!(handle(&json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());
        let r = handle(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).unwrap();
        assert_eq!(r["result"]["tools"].as_array().unwrap().len(), 3);
        let r = handle(&json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"filecrew_see","arguments":{"path":"x.pptx"}}})).unwrap();
        assert_eq!(r["result"]["isError"], true);
    }
}
