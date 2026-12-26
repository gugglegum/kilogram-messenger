//! Lossless byte runs in a UTF-8 session splice. No assumptions about
//! the pickle's fields, their order, or the ratchet implementation.
use super::*;

const MARK: u8 = 0xff; // Not a legal byte of UTF-8.

// One canonical decimal byte followed by a comma. A splice can start
// or end in the middle of any token. Never normalize a leading zero.
fn decimal(s: &[u8]) -> Option<(u8, usize)> {
    let n = s.iter().take(4).position(|b| *b == b',')?;
    if n == 0 || (n > 1 && s[0] == b'0') {
        return None;
    }
    let mut value = 0u8;
    for &d in &s[..n] {
        if !d.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(d - b'0')?;
    }
    Some((value, n + 1))
}

pub(super) fn pack(mut rest: &[u8]) -> Result<Vec<u8>> {
    ensure!(!rest.contains(&MARK), "invalid JSON splice");
    let mut out = Vec::with_capacity(rest.len());
    while !rest.is_empty() {
        let mut run = rest;
        let mut count = 0u8;
        while count < u8::MAX {
            let Some((_, n)) = decimal(run) else { break };
            count += 1;
            run = &run[n..];
        }
        if count < 4 {
            out.push(rest[0]);
            rest = &rest[1..];
        } else {
            out.extend_from_slice(&[MARK, count]);
            for _ in 0..count {
                let (b, n) = decimal(rest).context("invalid decimal run")?;
                out.push(b);
                rest = &rest[n..];
            }
        }
    }
    Ok(out)
}

pub(super) fn expand(mut rest: &[u8], out: &mut Vec<u8>) -> Result<()> {
    while let Some((&head, bytes)) = rest.split_first() {
        rest = bytes;
        if head == MARK {
            let (&len, values) = rest.split_first().context("missing splice length")?;
            ensure!(
                len >= 4 && usize::from(len) <= values.len(),
                "invalid splice length"
            );
            let (run, next) = values.split_at(usize::from(len));
            for b in run {
                write!(out, "{b},")?;
            }
            rest = next;
        } else {
            out.push(head);
        }
        ensure!(out.len() <= MAX_FRAME, "oversize session");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_decimal_splices_and_invalid_runs() -> Result<()> {
        let text = (0..=255)
            .cycle()
            .take(520)
            .map(|v| format!("{v},"))
            .collect::<String>();
        let text = format!("001,0,9,10,99,100,255,256,{text}5555,2");
        for start in 0..30 {
            for end in 0..8 {
                let slice = &text.as_bytes()[start..text.len() - end];
                let packed = pack(slice)?;
                assert!(packed.len() < slice.len() / 2);
                let mut out = Vec::new();
                expand(&packed, &mut out)?;
                assert_eq!(slice, out);
            }
        }
        for b in [vec![MARK], vec![MARK, 0], vec![MARK, 4, 0]] {
            assert!(expand(&b, &mut Vec::new()).is_err());
        }
        assert!(pack(&[MARK]).is_err());
        Ok(())
    }
}
