use clap::{Parser, Subcommand};
use filecrew::{DoOpts, SeeOpts};
use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;

/// See, edit and create Word, Excel, PowerPoint and OpenDocument files, and see and edit PDFs, by ref, keeping the original intact.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print a compact tree with refs (p3, t1.r2.c3, s1.B3, sl2.sh3 for pptx and odp, f1 and pg1 for pdf).
    See {
        file: PathBuf,
        /// Zoom in on one ref: p12, t2, t2.r3.c2, img1, s1, s1.A1:D20, s1.B3, sl2 and sl2.notes (pptx, odp), f1, pg2, pg2:pg5.
        r#ref: Option<String>,
        /// Max characters to print.
        #[arg(long, default_value_t = filecrew::DEFAULT_BUDGET)]
        budget: usize,
        /// Print everything (no budget).
        #[arg(long)]
        full: bool,
    },
    /// Run edits in one batch, e.g. "set t2.r3.c2 '41%'; replace p12 'Final'". Use - to read ops from stdin.
    Do {
        file: PathBuf,
        ops: String,
        /// Preview: print the changes, save nothing.
        #[arg(long)]
        dry: bool,
        /// Save to another file instead of in place.
        #[arg(long)]
        out: Option<PathBuf>,
        /// List every change. By default a long list is cut to 4,000 characters; the cut changes are still saved, so do not re-run the batch. To list them, run it with --dry --full on the unedited file first, or with --out so the original stays unedited.
        #[arg(long)]
        full: bool,
    },
    /// Create a blank .docx, .xlsx, .pptx, .odt, .ods or .odp, then run OPS on it if given. Never overwrites a file.
    New {
        file: PathBuf,
        /// Edits to run on the new file, as for `do`. Use - to read them from stdin.
        ops: Option<String>,
    },
    /// List the formats filecrew can edit.
    Formats,
    /// Run as a stdio MCP server.
    Mcp,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let res = match cli.cmd {
        Cmd::See { file, r#ref, budget, full } => filecrew::see(&file, &SeeOpts { focus: r#ref, budget, full }),
        Cmd::Do { file, ops, dry, out, full } => {
            let ops = if ops == "-" {
                let mut s = String::new();
                std::io::stdin().read_to_string(&mut s).map(|_| s).map_err(Into::into)
            } else {
                Ok(ops)
            };
            let run = if full { filecrew::run_do_full } else { filecrew::run_do };
            ops.and_then(|ops| run(&file, &ops, &DoOpts { dry, out }))
        }
        Cmd::New { file, ops } => {
            let ops = match ops.as_deref() {
                Some("-") => {
                    let mut s = String::new();
                    std::io::stdin().read_to_string(&mut s).map(|_| Some(s)).map_err(Into::into)
                }
                _ => Ok(ops),
            };
            ops.and_then(|ops| filecrew::new_file(&file, ops.as_deref(), filecrew::DEFAULT_BUDGET))
        }
        Cmd::Formats => Ok(filecrew::SUPPORTED
            .iter()
            .map(|(e, d)| format!(".{e}  {d}"))
            .chain(std::iter::once(format!(
                "{}  Macro-enabled Word, Excel and PowerPoint files: as above; macros are kept as they are and never run",
                filecrew::MACRO.iter().map(|(e, _)| format!(".{e}")).collect::<Vec<_>>().join(" ")
            )))
            .collect::<Vec<_>>()
            .join("\n")),
        Cmd::Mcp => filecrew::mcp::serve().map(|_| String::new()),
    };
    match res {
        Ok(s) => {
            if !s.is_empty() {
                println!("{s}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
