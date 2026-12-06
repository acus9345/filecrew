//! The reply of `do` is kept short: a long list of changes is cut to the
//! budget, and notes are never cut.

mod common;

use common::stress;
use filecrew::DoOpts;
use serde_json::json;

fn big_xlsx() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.xlsx");
    std::fs::write(&path, stress::xlsx(1000)).unwrap();
    (dir, path)
}

/// 600 edits of existing number cells: B9.. are plain numbers, and column D
/// of the same sheet holds formulas, so the reply carries a note.
fn ops(n: usize) -> String {
    (0..n).map(|i| format!("set s1.B{} {}", 9 + i, i)).collect::<Vec<_>>().join("; ")
}

fn dry() -> DoOpts {
    DoOpts { dry: true, out: None }
}

#[test]
fn a_long_reply_is_cut_but_keeps_its_notes_and_ending() {
    let (_d, path) = big_xlsx();
    let reply = filecrew::run_do(&path, &ops(600), &dry()).unwrap();
    assert!(reply.chars().count() <= filecrew::DEFAULT_BUDGET, "{} chars", reply.chars().count());
    assert!(reply.starts_with("~ s1.B9 0\n"), "{}", &reply[..40]);
    let lines: Vec<&str> = reply.lines().collect();
    let more = lines.iter().find(|l| l.starts_with("… +")).expect("a count of what was left out");
    assert!(more.ends_with(" more changes (--full)"), "{more}");
    let shown = lines.iter().filter(|l| l.starts_with("~ ")).count();
    assert_eq!(more, &format!("… +{} more changes (--full)", 600 - shown));
    // Notes and the ending are still there.
    assert!(reply.contains("· formulas recalculate on open"), "{reply}");
    assert!(reply.ends_with("dry run: nothing saved"), "{reply}");
}

#[test]
fn full_lists_every_change() {
    let (_d, path) = big_xlsx();
    let reply = filecrew::run_do_full(&path, &ops(600), &dry()).unwrap();
    assert_eq!(reply.lines().filter(|l| l.starts_with("~ ")).count(), 600);
    assert!(!reply.contains("more changes"));
    assert!(reply.contains("· formulas recalculate on open") && reply.ends_with("dry run: nothing saved"));
}

#[test]
fn a_cut_saved_reply_says_every_change_is_already_applied() {
    let (dir, path) = big_xlsx();
    let out = dir.path().join("out.xlsx");
    let reply = filecrew::run_do(&path, &ops(600), &DoOpts { dry: false, out: Some(out.clone()) }).unwrap();
    assert!(reply.chars().count() <= filecrew::DEFAULT_BUDGET, "{} chars", reply.chars().count());
    let more = reply.lines().find(|l| l.starts_with("… +")).expect("a count of what was left out");
    assert!(more.ends_with(" more changes (all saved; use --dry --full first, or --out, to list them)"), "{more}");
    assert!(reply.ends_with("saved out.xlsx"), "{reply}");
    // The cut changes are in the file, not just the listed ones.
    let last = filecrew::see(&out, &filecrew::SeeOpts { focus: Some("s1.B608".into()), ..Default::default() }).unwrap();
    assert!(last.starts_with("s1.B608 599"), "{last}");
}

#[test]
fn a_short_reply_is_unchanged_and_saved_is_reported() {
    let (dir, path) = big_xlsx();
    let out = dir.path().join("out.xlsx");
    let reply = filecrew::run_do(&path, &ops(3), &DoOpts { dry: false, out: Some(out) }).unwrap();
    assert!(reply.starts_with("~ s1.B9 0\n~ s1.B10 1\n~ s1.B11 2\n"), "{reply}");
    assert!(reply.ends_with("saved out.xlsx"), "{reply}");
    assert!(!reply.contains("more changes"));
}

#[test]
fn a_refusal_is_never_cut() {
    let (_d, path) = big_xlsx();
    // The 600th op is refused: the whole error comes back, whatever its length.
    let script = format!("{}; set s1.B700 41%", ops(600));
    let e = filecrew::run_do(&path, &script, &dry()).unwrap_err();
    let text = format!("{e:#}");
    assert!(text.contains("isn't formatted as a percentage"), "{text}");
}

#[test]
fn the_mcp_tool_takes_full() {
    let (_d, path) = big_xlsx();
    let call = |full: Option<bool>| {
        let mut args = json!({ "path": path.to_str().unwrap(), "ops": ops(600), "dry": true });
        if let Some(f) = full {
            args["full"] = json!(f);
        }
        let r = filecrew::mcp::handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"filecrew_do","arguments":args}})).unwrap();
        r["result"]["content"][0]["text"].as_str().unwrap().to_string()
    };
    assert!(call(None).contains("more changes (--full)"));
    assert!(call(Some(false)).contains("more changes (--full)"));
    let all = call(Some(true));
    assert!(!all.contains("more changes") && all.lines().filter(|l| l.starts_with("~ ")).count() == 600);
    let list = filecrew::mcp::handle(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).unwrap();
    let schema = &list["result"]["tools"][1]["inputSchema"]["properties"];
    assert_eq!(schema["full"]["type"], "boolean");
}

/// `see` on big files of every format stays within the budget (plus the one
/// "more" hint line `finish` adds), whole and zoomed.
#[test]
fn see_stays_within_the_budget_on_big_files() {
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<(&str, Vec<u8>, &str)> = vec![
        ("big.docx", stress::docx(40), "p1500"),
        ("big.xlsx", stress::xlsx(20_000), "s1.A10:F9000"),
        ("big.pptx", stress::pptx(60), "sl30"),
        ("big.odt", stress::odt(40), "p1500"),
        ("big.ods", stress::ods(20_000), "s1.A10:F9000"),
        ("big.pdf", stress::pdf(400, 1000), "f200"),
    ];
    for (name, bytes, zoom) in files {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let max = filecrew::DEFAULT_BUDGET + 160;
        let whole = filecrew::see(&path, &filecrew::SeeOpts::default()).unwrap();
        assert!(whole.chars().count() <= max, "{name}: {} chars", whole.chars().count());
        let opts = filecrew::SeeOpts { focus: Some(zoom.into()), ..Default::default() };
        let part = filecrew::see(&path, &opts).unwrap();
        assert!(part.chars().count() <= max, "{name} {zoom}: {} chars", part.chars().count());
    }
}

#[test]
fn a_cut_grid_still_points_at_a_ref_that_zooms() {
    for (name, bytes) in [("big.xlsx", stress::xlsx(1000)), ("big.ods", stress::ods(1000))] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let out = filecrew::see(&path, &filecrew::SeeOpts::default()).unwrap();
        let last = out.lines().find(|l| l.starts_with("… +")).expect("a cut");
        let hint = format!("more; see {name} s1.");
        assert!(last.starts_with("… +") && last.contains(&hint) && last.ends_with(" or --full"), "{name}: {last}");
        // The ref in the hint is one `see` accepts.
        let r = last.split(&format!("see {name} ")).nth(1).unwrap().trim_end_matches(" or --full");
        let zoom = filecrew::see(&path, &filecrew::SeeOpts { focus: Some(r.to_string()), ..Default::default() }).unwrap();
        assert!(!zoom.is_empty(), "{name}: {r}");
    }
}
