//! Content-stream tokens: operands and operators, for reading page text and
//! ToUnicode maps. Lenient where viewers are: a token that doesn't parse is
//! skipped, not an error. Inline images (`BI ... ID <data> EI`) are stepped
//! over. Nothing here allocates by a size the stream claims.

use super::lex::{Lexer, Obj, Val, is_regular, is_ws};
use anyhow::Result;

/// Most operands kept for one operator; a stream that piles up more is junk,
/// and only the newest are kept.
const MAX_OPERANDS: usize = 4096;

/// Call `f(operator, operands)` for each operator in `data`, in order.
pub fn for_each_op(data: &[u8], mut f: impl FnMut(&[u8], &[Obj]) -> Result<()>) -> Result<()> {
    let mut lex = Lexer::new(data, 0);
    let mut operands: Vec<Obj> = Vec::new();
    loop {
        lex.skip_ws();
        let Some(b) = lex.peek() else { break };
        let start = lex.pos;
        if is_regular(b) && !matches!(b, b'0'..=b'9' | b'+' | b'-' | b'.') {
            while lex.peek().is_some_and(is_regular) {
                lex.pos += 1;
            }
            let word = &data[start..lex.pos];
            let val = match word {
                b"true" => Some(Val::Bool(true)),
                b"false" => Some(Val::Bool(false)),
                b"null" => Some(Val::Null),
                _ => None,
            };
            if let Some(val) = val {
                operands.push(Obj { start, end: lex.pos, val });
                continue;
            }
            if word == b"ID" {
                lex.pos = skip_inline_image(data, lex.pos);
                operands.clear();
                continue;
            }
            f(word, &operands)?;
            operands.clear();
            continue;
        }
        if matches!(b, b')' | b'>' | b']' | b'{' | b'}') {
            lex.pos += 1;
            continue;
        }
        match lex.parse() {
            Ok(o) => {
                if operands.len() >= MAX_OPERANDS {
                    operands.drain(..MAX_OPERANDS / 2);
                }
                operands.push(o);
            }
            Err(_) => lex.pos = start + 1,
        }
    }
    Ok(())
}

/// After `ID`: one white-space byte, the image data, then `EI` standing alone.
/// Returns the offset after `EI` (or the end of the data).
fn skip_inline_image(data: &[u8], mut at: usize) -> usize {
    if data.get(at).copied().is_some_and(is_ws) {
        at += 1;
    }
    let mut i = at;
    while i + 1 < data.len() {
        if data[i] == b'E'
            && data[i + 1] == b'I'
            && (i == at || is_ws(data[i - 1]))
            && data.get(i + 2).is_none_or(|&c| is_ws(c))
        {
            return i + 2;
        }
        i += 1;
    }
    data.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ops(s: &[u8]) -> Vec<(String, usize)> {
        let mut v = Vec::new();
        for_each_op(s, |op, args| {
            v.push((String::from_utf8_lossy(op).into_owned(), args.len()));
            Ok(())
        })
        .unwrap();
        v
    }

    #[test]
    fn operators_and_operands() {
        let got = ops(b"BT /F1 12 Tf 1 0 0 1 72 700 Tm [(Hel) -20 (lo)] TJ (x) ' ET % comment\nq Q");
        let want = [("BT", 0), ("Tf", 2), ("Tm", 6), ("TJ", 1), ("'", 1), ("ET", 0), ("q", 0), ("Q", 0)];
        assert_eq!(got, want.iter().map(|(a, b)| (a.to_string(), *b)).collect::<Vec<_>>());
    }

    #[test]
    fn inline_images_and_junk_are_skipped() {
        let got = ops(b"BI /W 2 /H 1 /BPC 8 /CS /G ID \x00EIx\xffEI EI Q ) ] } 1 2 cm");
        assert_eq!(got, vec![("BI".to_string(), 0), ("Q".to_string(), 0), ("cm".to_string(), 2)]);
        // Unterminated things end the stream quietly.
        assert!(ops(b"(abc").len() <= 1);
        assert_eq!(ops(b"BI ID \x00\x01"), vec![("BI".to_string(), 0)]);
    }
}
