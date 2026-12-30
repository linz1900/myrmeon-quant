//! Ordered, side-effect-free fill counter for the controlled PAPER fixture.
use myrmeon_strategy::{serve_stateful, Error, Outputs};
use serde_json::Value;
use std::collections::BTreeSet;

const LIMIT: usize = 4096;

fn record<'a>(
    last: &mut (u64, u64),
    fills: &mut BTreeSet<&'a str>,
    epoch: u64,
    sequence: u64,
    fill: Option<&'a str>,
) -> Result<(), Error> {
    if epoch == 0 || epoch < last.0 || sequence <= last.1 {
        return Err("invalid or regressing event position".into());
    }
    if let Some(id) = fill {
        if id.len() != 64
            || !id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            || !fills.insert(id)
        {
            return Err("invalid or repeated fill identity".into());
        }
    }
    *last = (epoch, sequence);
    Ok(())
}

fn position(text: &str) -> Result<u64, Error> {
    let value = text.parse::<u64>()?;
    if text != value.to_string() {
        return Err("noncanonical position".into());
    }
    Ok(value)
}

fn apply(state: &mut String, event: Option<&Value>) -> Result<Outputs, Error> {
    if state.len() > LIMIT {
        return Err("oversized callback history".into());
    }
    let mut fills = BTreeSet::new();
    let mut last = (0, 0);
    // Every step starts from the supplied checkpoint, including after a restart.
    if !state.is_empty() {
        for item in state.split(',') {
            let fields: Vec<_> = item.split(':').collect();
            let (epoch, sequence, fill) = match fields.as_slice() {
                ["FILL_APPLIED", epoch, sequence, id] => (*epoch, *sequence, Some(*id)),
                ["ORDER_TERMINAL", epoch, sequence] => (*epoch, *sequence, None),
                _ => return Err("invalid callback history".into()),
            };
            record(
                &mut last,
                &mut fills,
                position(epoch)?,
                position(sequence)?,
                fill,
            )?;
        }
    }
    let Some(event) = event else {
        return Ok([("count".into(), Some(fills.len().to_string()))].into());
    };
    let kind = event["kind"].as_str().ok_or("missing event kind")?;
    let fill = match kind {
        "FILL_APPLIED" => Some(event["fill_ref"].as_str().ok_or("missing fill identity")?),
        "ORDER_TERMINAL" => None,
        _ => return Ok(Outputs::new()),
    };
    let epoch = event["epoch"].as_u64().ok_or("invalid epoch")?;
    let sequence = event["sequence"].as_u64().ok_or("invalid sequence")?;
    record(&mut last, &mut fills, epoch, sequence, fill)?;
    let mut entry = format!("{kind}:{epoch}:{sequence}");
    if let Some(id) = fill {
        entry.push(':');
        entry.push_str(id);
    }
    if state.len() + usize::from(!state.is_empty()) + entry.len() > LIMIT {
        return Err("event history exceeds callback capacity".into());
    }
    if !state.is_empty() {
        state.push(',');
    }
    state.push_str(&entry);
    Ok(Outputs::new())
}

fn main() -> Result<(), Error> {
    serve_stateful("paused_fills", 1, |step, state| {
        apply(state.ok_or("stateful protocol required")?, step.event())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fill(epoch: u64, sequence: u64, id: &str) -> Value {
        json!({"kind":"FILL_APPLIED","epoch":epoch,"sequence":sequence,"fill_ref":id})
    }

    fn terminal(epoch: u64, sequence: u64) -> Value {
        json!({"kind":"ORDER_TERMINAL","epoch":epoch,"sequence":sequence})
    }

    #[test]
    fn three_owned_fills_then_one_sale_across_a_gap() {
        let mut state = String::new();
        let [a, b, c, d] = ["a", "b", "c", "d"].map(|s| s.repeat(64));
        assert_eq!(
            apply(&mut state, None).unwrap()["count"].as_deref(),
            Some("0")
        );
        for event in [
            fill(1, 11, &a),
            fill(1, 14, &b),
            terminal(1, 15),
            fill(1, 16, &c),
            terminal(1, 17),
        ] {
            assert!(apply(&mut state, Some(&event)).unwrap().is_empty());
        }
        let expected = format!("FILL_APPLIED:1:11:{a},FILL_APPLIED:1:14:{b},ORDER_TERMINAL:1:15,FILL_APPLIED:1:16:{c},ORDER_TERMINAL:1:17");
        assert_eq!(state, expected);
        let ack = json!({"kind":"ORDER_ACKNOWLEDGED","epoch":3,"sequence":24});
        assert!(apply(&mut state, Some(&ack)).unwrap().is_empty());
        assert_eq!(
            apply(&mut state, None).unwrap()["count"].as_deref(),
            Some("3")
        );
        assert_eq!(state, expected);
        apply(&mut state, Some(&fill(3, 25, &d))).unwrap();
        apply(&mut state, Some(&terminal(3, 26))).unwrap();
        assert_eq!(
            apply(&mut state, None).unwrap()["count"].as_deref(),
            Some("4")
        );
    }

    #[test]
    fn rejection_preserves_the_last_commit() {
        let id = "a".repeat(64);
        let committed = format!("FILL_APPLIED:2:10:{id}");
        for event in [
            fill(2, 11, &id),
            fill(2, 11, &"A".repeat(64)),
            fill(2, 11, &"z".repeat(64)),
            fill(2, 11, "abc"),
            terminal(1, 11),
            terminal(2, 10),
            terminal(3, 9),
            terminal(0, 12),
            terminal(3, 0),
            json!({"kind":"FILL_APPLIED","epoch":2,"sequence":11}),
            json!({"kind":"ORDER_TERMINAL","epoch":true,"sequence":11}),
            json!({"kind":"ORDER_TERMINAL","epoch":2,"sequence":11.5}),
        ] {
            let mut state = committed.clone();
            assert!(apply(&mut state, Some(&event)).is_err());
            assert_eq!(state, committed);
        }
    }

    #[test]
    fn malformed_checkpoint_cannot_supply_a_count() {
        let first = format!("FILL_APPLIED:1:1:{}", "1".repeat(64));
        for mut state in [
            "ORDER_TERMINAL:01:2".into(),
            "FILL_APPLIED:1:2".into(),
            format!("{first},FILL_APPLIED:1:2:{}", "1".repeat(64)),
            format!("{first},ORDER_TERMINAL:2:1"),
            format!("{first},"),
        ] {
            assert!(apply(&mut state, None).is_err());
        }
    }

    #[test]
    fn bounded_history_never_truncates() {
        let mut state = String::new();
        for sequence in 1..=512 {
            let before = state.clone();
            if apply(&mut state, Some(&terminal(1, sequence))).is_err() {
                assert_eq!(state, before);
                assert!(state.len() <= LIMIT);
                assert!(state.len() + format!(",ORDER_TERMINAL:1:{sequence}").len() > LIMIT);
                return;
            }
        }
        panic!("history limit was not enforced");
    }
}
