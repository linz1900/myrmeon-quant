//! Only the observing test parent knows the whole tape. Each owner receives
//! a separately pinned prefix. The simulator carries its book across clients.
use super::*;
use crate::local_depth::IncrementalDepth;

const PINS: &str = "MYRMEON_CASH_STREAM_PINS";

fn pins() -> Vec<Digest> {
    let hashes = std::env::var(PINS)
        .unwrap()
        .split(',')
        .map(|s| Digest::parse_hex(s).unwrap())
        .collect::<Vec<_>>();
    assert!((1..=3).contains(&hashes.len()));
    assert_eq!(pinned(INPUT), hashes[0]);
    hashes
}

pub(super) fn restrict_client(cmd: &mut Command, step: usize) {
    let all = pins();
    assert_eq!(all.len(), 3);
    let known = all[..step].iter().map(|pin| pin.hex()).collect::<Vec<_>>();
    cmd.env(PINS, known.join(","));
}

// Project an earlier request from the observed rows and the unchanged
// contract. Every earlier digest must match the independent parent.
fn prefix(request: &Json, through: usize) -> Json {
    let rows = array(request, "rows").unwrap();
    let doc = request
        .clone()
        .set("rows", Json::array(rows[..through].to_vec()))
        .set(
            "as_of_ns",
            field(&rows[through - 1], "available_at_ns")
                .unwrap()
                .clone(),
        );
    assert_eq!(Digest::of_json(&doc), pins()[through - 1]);
    doc
}

pub(super) fn visible(lane: &Path, step: usize) -> (Digest, Json) {
    assert!((1..=3).contains(&step));
    let root = lane.parent().unwrap();
    assert!(!root.join("experiment.json").exists());
    for future in step + 1..=3 {
        assert!(!root.join(format!("visible-{future}.json")).exists());
    }
    let path = root.join(format!("visible-{step}.json"));
    use std::io::Read;
    let mut raw = Vec::new();
    std::fs::File::open(path)
        .unwrap()
        .take((INPUT_LIMIT + 1) as u64)
        .read_to_end(&mut raw)
        .unwrap();
    assert!(raw.len() <= INPUT_LIMIT);
    let known = pins();
    if let Ok(stage) = std::env::var(STAGE) {
        assert_eq!(known.len(), step);
        eprintln!(
            "CASH_VISIBLE stage={stage} rows={step} client_pins={}",
            known.len()
        );
    } else {
        assert_eq!(known.len(), 3);
    }
    let through = known[step - 1];
    assert_eq!(Digest::of(&raw), through);
    let request = Json::parse(std::str::from_utf8(&raw).unwrap()).unwrap();
    assert_eq!(request.canonical_bytes(), raw);
    assert_eq!(array(&request, "rows").unwrap().len(), step);
    for pos in 1..=step {
        prefix(&request, pos);
    }
    (through, request)
}

impl Case {
    // A subsequent row never changes the input identity of an earlier
    // committed audit. Restore against the exact earlier visible contract.
    pub(super) fn prior_case(&self, through: usize) -> Self {
        Self {
            request: prefix(&self.request, through),
            pin: pins()[through - 1],
            lane: self.lane.clone(),
            cfg: self.cfg.clone(),
            mode: self.mode,
            kind: self.kind,
            order_step: self.order_step,
        }
    }
}

pub(super) struct Feed {
    catalog: LocalListings,
    binding: SourceBinding,
    depth: IncrementalDepth,
    consumed: usize,
}

impl Feed {
    pub(super) fn new(request: &Json) -> Result<Self> {
        let (catalog, binding) = crate::local_depth::inspect::catalog_binding(request)?;
        let depth = IncrementalDepth::new(
            binding.clone(),
            DepthRole::Simulation,
            TimelineId::new("local")?,
        );
        Ok(Self {
            catalog,
            binding,
            depth,
            consumed: 0,
        })
    }

    fn push(&mut self, raw: &Json) -> Result<NormalizedMarketEvent> {
        let now = LogicalTime::new(TimelineId::new("local")?, raw.int_field("available_at_ns")?);
        let event = self.depth.push(&self.catalog, raw, &now)?;
        self.consumed += 1;
        Ok(event)
    }

    pub(super) fn advance(
        &mut self,
        run: &mut Run<'_>,
        clock: &VirtualClock,
        request: &Json,
    ) -> Result<(NormalizedMarketEvent, MarketCut)> {
        let rows = array(request, "rows")?;
        assert_eq!(rows.len(), run.processed + 1);
        // A new client rebuilds source continuity only. Historical orders
        // have already been audited against the Journal and native capture.
        while self.consumed < run.processed {
            self.push(&rows[self.consumed])?;
        }
        assert_eq!(self.consumed, run.processed);
        let row = self.push(&rows[run.processed])?;
        run.request = Digest::of_json(request);
        run.total = rows.len();
        let cut = run.apply_book(&row, &self.binding, clock)?;
        Ok((row, cut))
    }

    pub(super) fn receive(&self, lane: &Path, step: usize) -> (Digest, Json) {
        assert_eq!(self.consumed + 1, step);
        if step > 1 {
            let path = lane.parent().unwrap().join(format!("visible-{step}.json"));
            assert!(!path.exists());
            eprintln!("CASH_NEXT step={step} after={}", pins()[step - 2].hex());
            let deadline = Instant::now() + Duration::from_secs(30);
            while !path.exists() {
                assert!(Instant::now() < deadline, "missing incremental input");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        visible(lane, step)
    }
}
