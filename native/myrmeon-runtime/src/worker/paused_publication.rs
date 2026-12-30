//! A controlled paused Worker must expose the exact candidate identity to
//! its independent owner before replacing the only readable predecessor.
//! A replacement can inspect an interrupted publication without applying it.
use super::{invalid, require, Digest, Json, Result};
use crate::worker_checkpoint::EncodedCheckpoint;
use std::io::{BufRead, Read, Write};

const PROTOCOL: &str = "myrmeon-paused-step/1";

pub(super) fn enabled(header: &Json) -> Result<bool> {
    if header.get("publication").is_none() {
        return Ok(false);
    }
    require(header.str_field("publication")? == PROTOCOL)?;
    let seq = |name| {
        header
            .get(name)
            .ok_or_else(invalid)?
            .uint_field::<u64>("sequence")
    };
    let after = seq("after")?;
    let through = seq("through")?;
    require(match header.str_field("operation")? {
        "ANCHOR" => after == through,
        "APPLY" => after.checked_add(1) == Some(through),
        _ => false,
    })?;
    Ok(true)
}

pub(super) fn request(header: &Json, generation: u64, candidate: &EncodedCheckpoint) -> Result<()> {
    let frame = Json::object()
        .set("schema", Json::str("myrmeon-paused-step-prepared/1"))
        .set("header_digest", Json::str(Digest::of_json(header).hex()))
        .set(
            "through",
            header.get("through").ok_or_else(invalid)?.clone(),
        )
        .set("checkpoint_generation", Json::int(generation as i64))
        .set("file_digest", Json::str(candidate.paused_digest().hex()));
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{}", frame.canonical_string()).map_err(|_| invalid())?;
    stdout.flush().map_err(|_| invalid())?;
    // The controlling process owns the timeout and the other end of both
    // pipes. Missing or mismatched confirmation leaves the predecessor intact.
    let mut confirmation = Vec::new();
    std::io::stdin()
        .lock()
        .take(66)
        .read_until(b'\n', &mut confirmation)
        .map_err(|_| invalid())?;
    require(confirmation == format!("{}\n", Digest::of_json(&frame).hex()).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_paper_step_never_skips_an_unobserved_position() {
        let point = |seq| Json::object().set("sequence", Json::int(seq));
        let ordinary = Json::object()
            .set("operation", Json::str("APPLY"))
            .set("after", point(23));
        assert!(!enabled(&ordinary).unwrap());
        let step = ordinary.set("publication", Json::str(PROTOCOL));
        assert!(enabled(&step.clone().set("through", point(24))).unwrap());
        for seq in [22, 23, 25, 34] {
            assert!(enabled(&step.clone().set("through", point(seq))).is_err());
        }
        let first = step
            .set("through", point(23))
            .set("operation", Json::str("ANCHOR"));
        assert!(enabled(&first).unwrap());
        assert!(enabled(&first.clone().set("publication", Json::Null)).is_err());
        assert!(enabled(&first.set("operation", Json::str("DECIDE"))).is_err());
    }
}
