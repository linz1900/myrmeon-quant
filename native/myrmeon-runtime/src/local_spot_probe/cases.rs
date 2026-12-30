//! Known disposable Wave 2 input. The original process fixture stays immutable.
use super::*;

pub(super) const ORIGINAL_TRACE: &str =
    "b1ebacf5a55ce3e85138e61085c0a0fd01586b00651e5a66f14014b626cd6286";

pub(super) fn original_binding(role: DepthRole) -> SourceBinding {
    binding("local-cash", "asset-171", "btc", role)
}

pub(super) struct Trial {
    listings: LocalListings,
    rows: Vec<Json>,
    target: SourceBinding,
    pub(super) bps: i64,
    pub(super) label: &'static str,
}

impl Trial {
    pub(super) fn original() -> Self {
        let (listings, rows) = tape();
        Self {
            listings,
            rows,
            target: original_binding(DepthRole::Simulation),
            bps: 10,
            label: "T4_REFERENCE",
        }
    }

    pub(super) fn terms(&self) -> &SpotTerms {
        let row = &self.rows[0];
        let terms = self
            .listings
            .resolve(
                &self.target.venue,
                self.target.product,
                &InstrumentId::new(row.str_field("native").unwrap()).unwrap(),
                row.int_field("occurred_at_ns").unwrap(),
                row.int_field("available_at_ns").unwrap(),
            )
            .unwrap();
        assert_eq!(terms.id().listing, self.target.instrument);
        assert_eq!(terms.fee_bps().raw(), self.bps);
        terms
    }

    pub(super) fn reader(&self, role: DepthRole) -> LocalDepth {
        let mut target = self.target.clone();
        target.authorized_scope = role.scope().into();
        load(&self.listings, &self.rows, target, role).unwrap()
    }
}

#[test]
fn disposable_cash_listing_matches_replayed_prefixes() {
    let original = Trial::original();
    let mut catalog = definitions().as_array().unwrap().clone();
    catalog.push(
        catalog[0]
            .clone()
            .set("venue", Json::str("v9x-70"))
            .set("listing", Json::str("i7p-31"))
            .set("base", Json::str("u-12"))
            .set("quote", Json::str("u-63"))
            .set("settlement", Json::str("u-63"))
            .set("tick", Json::str("0.05"))
            .set("step", Json::str("0.01"))
            .set("fee_bps", Json::int(37)),
    );
    let pin = Digest::parse_hex("187ccdf91f2c59ec22e45371083a958d5c47f20a3aac9fd0f5431f8be9328f02")
        .unwrap();
    let case = Trial {
        listings: LocalListings::read(&Json::array(catalog), pin).unwrap(),
        rows: original
            .rows
            .iter()
            .cloned()
            .map(|row| {
                row.set("venue", Json::str("v9x-70"))
                    .set("alias", Json::str("x1"))
            })
            .collect(),
        target: binding("v9x-70", "i7p-31", "x1", DepthRole::Simulation),
        bps: 37,
        label: "W2_VARIANT",
    };
    // The collided ticker still resolves on the old venue in the extended catalog.
    let terms = case.terms();
    let prior = case
        .listings
        .resolve(
            &original.target.venue,
            Product::Spot,
            terms.native(),
            10,
            12,
        )
        .unwrap();
    assert_eq!(prior.digest(), original.terms().digest());
    assert_ne!(prior.id(), terms.id());
    assert_ne!(prior.assets(), terms.assets());
    let mut wrong = case.target.clone();
    wrong.instrument = original.target.instrument.clone();
    assert!(load(&case.listings, &case.rows, wrong, DepthRole::Simulation).is_err());
    let mut wrong = case.target.clone();
    wrong.alias = original.target.alias.clone();
    assert!(load(&case.listings, &case.rows, wrong, DepthRole::Simulation).is_err());
    let mut reader = case.reader(DepthRole::Simulation);
    let event = HistoricalMarketAdapter::next_event(&mut reader)
        .unwrap()
        .unwrap();
    assert!(market(&event, prior, &case.target, &event.logical_time).is_err());
    let valid = |mode| {
        terms.check_order(
            mode,
            Price::parse("100").unwrap(),
            myrmeon_core::Qty::parse("0.8").unwrap(),
        )
    };
    valid(Mode::Paper).unwrap();
    for (price, qty) in [("100.01", "0.8"), ("100", "0.801")] {
        let price = Price::parse(price).unwrap();
        let qty = myrmeon_core::Qty::parse(qty).unwrap();
        prior.check_order(Mode::Paper, price, qty).unwrap();
        assert!(terms.check_order(Mode::Paper, price, qty).is_err());
    }
    for mode in [Mode::Live, Mode::LiveControlled] {
        assert!(matches!(
            valid(mode),
            Err(myrmeon_core::EconError::Unsupported(_))
        ));
    }
    check_reference(&case);
    assert_ne!(compare(&case).hex(), ORIGINAL_TRACE);
}
