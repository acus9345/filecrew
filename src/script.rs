//! The `do` mini-language: `verb arg arg; verb arg ...`.
//!
//! Ops are separated by `;` or newlines. Arguments are bare words or quoted
//! with `'...'` or `"..."`; inside quotes `\'`, `\"`, `\\`, `\n` and `\t`
//! are escapes. A quote may start mid-word (`'My Sheet'!B3`).

use anyhow::{Result, bail};

#[derive(Debug, Clone, PartialEq)]
pub struct Arg {
    pub text: String,
    pub quoted: bool,
}

#[derive(Debug, Clone)]
pub struct Op {
    pub verb: String,
    pub args: Vec<Arg>,
    /// The op as written, for error messages.
    pub source: String,
}

impl Op {
    pub fn expect_args(&self, n: usize, usage: &str) -> Result<()> {
        if self.args.len() != n {
            bail!("usage: {usage}");
        }
        Ok(())
    }
}

pub fn parse(script: &str) -> Result<Vec<Op>> {
    let mut ops = Vec::new();
    let mut args: Vec<Arg> = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut quoted = false;
    let mut src = String::new();
    let mut chars = script.chars().peekable();

    let flush_word = |args: &mut Vec<Arg>, cur: &mut String, in_word: &mut bool, quoted: &mut bool| {
        if *in_word {
            args.push(Arg { text: std::mem::take(cur), quoted: *quoted });
        }
        *in_word = false;
        *quoted = false;
    };
    let flush_op = |ops: &mut Vec<Op>, args: &mut Vec<Arg>, src: &mut String| -> Result<()> {
        if !args.is_empty() {
            let mut a = std::mem::take(args);
            let verb = a.remove(0);
            if verb.quoted {
                bail!("an op must start with a verb, got '{}'", verb.text);
            }
            ops.push(Op { verb: verb.text.to_lowercase(), args: a, source: src.trim().to_string() });
        }
        src.clear();
        Ok(())
    };

    while let Some(c) = chars.next() {
        match c {
            ';' | '\n' | '\r' => {
                flush_word(&mut args, &mut cur, &mut in_word, &mut quoted);
                flush_op(&mut ops, &mut args, &mut src)?;
            }
            c if c.is_whitespace() => {
                src.push(c);
                flush_word(&mut args, &mut cur, &mut in_word, &mut quoted);
            }
            '\'' | '"' => {
                src.push(c);
                in_word = true;
                quoted = true;
                let q = c;
                let mut closed = false;
                while let Some(d) = chars.next() {
                    src.push(d);
                    if d == q {
                        closed = true;
                        break;
                    }
                    if d == '\\' {
                        match chars.next() {
                            Some(e) => {
                                src.push(e);
                                cur.push(match e {
                                    'n' => '\n',
                                    't' => '\t',
                                    other => other,
                                });
                            }
                            None => cur.push('\\'),
                        }
                    } else {
                        cur.push(d);
                    }
                }
                if !closed {
                    bail!("unclosed {q} quote");
                }
            }
            c => {
                src.push(c);
                in_word = true;
                cur.push(c);
            }
        }
    }
    flush_word(&mut args, &mut cur, &mut in_word, &mut quoted);
    flush_op(&mut ops, &mut args, &mut src)?;
    if ops.is_empty() {
        bail!("no ops given");
    }
    Ok(ops)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses() {
        let ops = parse("set t2.r3.c2 '41%'; replace p12 \"Q3 \\\"final\\\"\"\nsub * 'a;b' 'c'").unwrap();
        assert_eq!(ops.len(), 3);
        assert_eq!(ops[0].verb, "set");
        assert_eq!(ops[0].args[1], Arg { text: "41%".into(), quoted: true });
        assert_eq!(ops[1].args[1].text, "Q3 \"final\"");
        assert_eq!(ops[2].args[1].text, "a;b");
        let ops = parse("set 'My Sheet'!B3 42").unwrap();
        assert_eq!(ops[0].args[0].text, "My Sheet!B3");
        assert!(!ops[0].args[1].quoted);
        assert!(parse("set p1 'oops").is_err());
        assert!(parse("  ;  ").is_err());
    }
}
