//! One synthetic wallet with identical schedules on two independent listings.
use myrmeon_core::Json;

pub(super) fn tiered(account: &Json) -> Json {
    let listings = account
        .config_array("listings")
        .unwrap()
        .unwrap()
        .iter()
        .map(|listing| {
            let fee = listing.get("fee").unwrap();
            let zero = fee.config_array("tiers").unwrap().unwrap()[0].clone();
            let tier = |volume: &str, bps: i64| {
                zero.clone()
                    .set("volume", Json::str(volume))
                    .set("maker_bps", Json::int(bps))
                    .set("taker_bps", Json::int(bps))
            };
            let tiers = Json::array(vec![tier("0", 10), tier("50", 2), tier("100", 1)]);
            listing.clone()
                .set("tier_basis", Json::str("local-listing-turnover/1"))
                .set("fee", fee.clone().set("tiers", tiers))
        })
        .collect();
    account.clone().set("listings", Json::array(listings))
}
