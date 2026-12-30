//! Local PAPER example. All mutable state belongs to the supplied checkpoint.
use myrmeon_strategy::{serve_stateful, Error, Outputs};

const SCALE: i128 = 100_000_000;

fn quantity(text: &str) -> Result<i128, Error> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if fraction.len() > 8 || !text.bytes().all(|c| c.is_ascii_digit() || c == b'.') {
        return Err("expected a nonnegative quantity".into());
    }
    let part = format!("{fraction:0<8}").parse::<i128>()?;
    Ok(whole.parse::<i128>()?.checked_mul(SCALE)
        .and_then(|value| value.checked_add(part)).ok_or("quantity overflow")?)
}

fn main() -> Result<(), Error> {
    serve_stateful("execution_score", 2, |step, state| {
        let state = state.ok_or("event subscription required")?;
        let mut fields = if state.is_empty() { "0,0,0" } else { state.as_str() }.split(',');
        let mut score = fields.next().ok_or("missing score")?.parse::<u64>()?;
        let mut qty = quantity(fields.next().ok_or("missing quantity")?)?;
        let mut price = fields.next().ok_or("missing price")?.to_owned();
        if fields.next().is_some() {
            return Err("unexpected field".into());
        }
        let Some(event) = step.event() else {
            return Ok([("count".into(), Some(score.to_string()))].into());
        };
        match event["kind"].as_str().ok_or("missing kind")? {
            "FILL_APPLIED" => {
                let report = &event["report"];
                let size = quantity(report["qty"].as_str().ok_or("missing fill quantity")?)?;
                qty = qty.checked_add(size).ok_or("quantity overflow")?;
                price = report["price"].as_str().ok_or("missing fill price")?.to_owned();
                score = score.checked_add(2).ok_or("score overflow")?;
            }
            "ORDER_TERMINAL" => score = score.checked_add(3).ok_or("score overflow")?,
            _ => return Ok(Outputs::new()),
        }
        let total = format!("{}.{:08}", qty / SCALE, qty % SCALE);
        let total = total.trim_end_matches('0').trim_end_matches('.');
        *state = format!("{score},{total},{price}");
        Ok(Outputs::new())
    })
}
