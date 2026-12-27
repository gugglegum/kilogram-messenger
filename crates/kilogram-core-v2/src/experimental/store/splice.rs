//! Lossless byte runs in a UTF-8 session splice. No assumptions about
//! the pickle's fields, their order, or the ratchet implementation.
use super::*;

const MARK: u8 = 0xff; // Not a legal byte of UTF-8.

// Short code for a frequent exact JSON substring. Never interpret the
// number that follows it. A different syntax uses ordinary literals/runs.
#[cfg(not(feature = "redb-control"))]
const INDEX: &[u8] = br#"],"index":"#;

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
        #[cfg(not(feature = "redb-control"))]
        if count == 31
            && let Some(n) = run.iter().take(4).position(|b| *b == b']')
            && run[n..].starts_with(INDEX)
        {
            // Include the thirty-second decimal without a trailing comma.
            let mut last = [b','; 4];
            last[..n].copy_from_slice(&run[..n]);
            if let Some((b, _)) = decimal(&last) {
                out.extend_from_slice(&[MARK, 1]);
                for _ in 0..31 {
                    let (value, used) = decimal(rest).context("invalid decimal run")?;
                    out.push(value);
                    rest = &rest[used..];
                }
                out.push(b);
                rest = &run[n + INDEX.len()..];
                continue;
            }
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
            #[cfg(not(feature = "redb-control"))]
            if len == 1 {
                let (packed, next) = values.split_at_checked(32).context("short byte array")?;
                for b in &packed[..31] {
                    write!(out, "{b},")?;
                }
                write!(out, "{}", packed[31])?;
                out.extend_from_slice(INDEX);
                ensure!(out.len() <= MAX_FRAME, "oversize session");
                rest = next;
                continue;
            }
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
    #[cfg(not(feature = "redb-control"))]
    #[test]
    fn literal_array_and_counter_round_trip() -> Result<()> {
        for last in ["0", "12", "255", "01", "256", "", "-1"] {
            let input = format!("{}{}],\"index\":100", "9,".repeat(31), last);
            let short = pack(input.as_bytes())?;
            assert_eq!(short[1] == 1, matches!(last, "0" | "12" | "255"));
            let mut restored = Vec::new();
            expand(&short, &mut restored)?;
            assert_eq!(restored, input.as_bytes());
        }
        assert!(expand(&[MARK, 1, 1], &mut Vec::new()).is_err());
        Ok(())
    }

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
