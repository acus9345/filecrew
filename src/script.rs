//! The `do` mini-language: `verb arg arg; verb arg ...`.
//!
//! Ops are separated by `;` or newlines. Arguments are bare words or quoted
//! with `'...'` or `"..."`; inside quotes `\'`, `\"`, `\\`, `\n` and `\t`
//! are escapes. A quote may start mid-word (`'My Sheet'!B3`).
//!
//! In `set REF =FORMULA` the formula runs to the end of the op and is taken as
//! written, spaces and quotes included: `set s1.B1 =IF(A1="x", 'My Sheet'!C1, 2)`.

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
            '=' if !in_word && args.len() == 2 && !args[0].quoted && args[0].text.eq_ignore_ascii_case("set") => {
                // A formula: everything up to a `;` or line end outside quotes.
                let mut text = String::from(c);
                let mut quote = None;
                while let Some(&d) = chars.peek() {
                    match quote {
                        None if matches!(d, ';' | '\n' | '\r') => break,
                        None if matches!(d, '\'' | '"') => quote = Some(d),
                        Some(q) if q == d => quote = None,
                        _ => {}
                    }
                    text.push(d);
                    chars.next();
                }
                if let Some(q) = quote {
                    bail!("unclosed {q} quote");
                }
                src.push_str(&text);
                args.push(Arg { text: text.trim_end().to_string(), quoted: false });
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
                    } else if d == '\r' && chars.peek() == Some(&'\n') {
                        // A Windows line end inside quotes is one line break.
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

    #[test]
    fn a_formula_is_taken_as_written() {
        let ops = parse("set s1.B1 =IF(A1=\"a;b\", 'My Sheet'!C1, 2) ; set s1.B2 =\"say \"\"hi\"\"\"\nset s1.B3 7").unwrap();
        assert_eq!(ops.len(), 3);
        assert_eq!(ops[0].args[1], Arg { text: "=IF(A1=\"a;b\", 'My Sheet'!C1, 2)".into(), quoted: false });
        assert_eq!(ops[1].args[1].text, "=\"say \"\"hi\"\"\"");
        assert_eq!(ops[2].args[1].text, "7");
        // Quoted, it is text; and only `set` takes formulas.
        assert!(parse("set s1.B1 '=A1'").unwrap()[0].args[1].quoted);
        assert_eq!(parse("sub p1 =a =b").unwrap()[0].args.len(), 3);
        assert!(parse("set s1.B1 =IF(A1=\"x,1)").is_err());
    }

    #[test]
    fn a_windows_line_end_in_quotes_is_one_line_break() {
        assert_eq!(parse("set s1.A1 'a\r\nb'").unwrap()[0].args[1].text, "a\nb");
    }
}
