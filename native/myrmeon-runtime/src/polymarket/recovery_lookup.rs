//! Independent CLOB views of the same recorded hash. The filtered index only
//! retains recent closed orders. An empty result says nothing about execution.
use super::*;

pub(super) const CONFLICT: &str = "ORDER_LOOKUP_IDENTITY_CONFLICT";
const MISSING: &str = "ORDER_LOOKUP_NOT_FOUND";
const NO_ID: &str = "ORDER_LOOKUP_NO_ID";
const PAGING: &str = "ORDER_LOOKUP_PAGING_UNVERIFIED";

fn lookup(
    order: B256,
    mut get: impl FnMut(&str) -> Result<Option<Json>>,
) -> Result<(Option<Json>, &'static str)> {
    if order == B256::ZERO {
        return Err(invalid(CONFLICT));
    }
    let expected = format!("{order:#x}");
    let reason = match get(&format!("/data/order/{expected}"))? {
        None | Some(Json::Null) => MISSING,
        Some(Json::Object(ref fields)) if fields.is_empty() => NO_ID,
        Some(row) => match row.get("id").and_then(Json::as_str) {
            None | Some("") => return Err(invalid(NO_ID)),
            Some(id) if id == expected => return Ok((Some(row), "")),
            _ => return Err(invalid(CONFLICT)),
        },
    };
    let mut found = None;
    for row in pages(&format!("/data/orders?id={expected}"), get)? {
        if row.str_field("id").ok() != Some(expected.as_str()) || found.is_some() {
            return Err(invalid(CONFLICT));
        }
        found = Some(row);
    }
    Ok((found, reason))
}

pub(super) fn pages(
    base: &str, mut get: impl FnMut(&str) -> Result<Option<Json>>,
) -> Result<Vec<Json>> {
    let mut path = base.to_owned();
    let mut seen = BTreeSet::new();
    let mut all = Vec::new();
    for _ in 0..8 {
        let page = get(&path)?.ok_or_else(|| invalid(PAGING))?;
        let rows = array(&page, "data").map_err(|_| invalid(PAGING))?;
        if page.get("error").is_some()
            || page.uint_field::<usize>("count").ok() != Some(rows.len())
            || !page.uint_field::<usize>("limit").is_ok_and(|n| n > 0 && n >= rows.len())
        {
            return Err(invalid(PAGING));
        }
        if all.len() + rows.len() > 2000 {
            return Err(invalid(PAGING));
        }
        all.extend_from_slice(rows);
        let cursor = page.str_field("next_cursor").map_err(|_| invalid(PAGING))?;
        if cursor == "LTE=" {
            return Ok(all);
        }
        if cursor.is_empty() || cursor.len() > 1024
            || !cursor.bytes().all(|b| b.is_ascii_graphic())
            || !seen.insert(cursor.to_owned())
        {
            return Err(invalid(PAGING));
        }
        let encoded = percent_encoding::utf8_percent_encode(cursor, percent_encoding::NON_ALPHANUMERIC);
        let separator = if base.contains('?') { '&' } else { '?' };
        path = format!("{base}{separator}next_cursor={encoded}");
    }
    Err(invalid(PAGING))
}

impl Client {
    pub(super) fn recovery_lookup(&self, t: &Tracked) -> Result<(Option<(Qty, OrderStatus)>, &'static str)> {
        let (row, missing) = lookup(t.order, |path| self.clob_optional(path))?;
        let state = row.as_ref().map(|r| self.validate_order_state(t, r)).transpose()?;
        Ok((state, missing))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(data: Vec<Json>, next: &str) -> Json {
        Json::object()
            .set("count", Json::int(data.len() as i64))
            .set("limit", Json::int(100))
            .set("data", Json::array(data))
            .set("next_cursor", Json::str(next))
    }

    #[test]
    fn recovery_lookup_uses_complete_filtered_pages_without_inferring_terminal() {
        let order = B256::from([3; 32]);
        let row = Json::object().set("id", Json::str(format!("{order:#x}")));
        let mut paths = Vec::new();
        let mut replies = [None, Some(page(vec![], "A+/=")), Some(page(vec![row.clone()], "LTE="))].into_iter();
        let (found, _) = lookup(order, |path| {
            paths.push(path.to_owned());
            Ok(replies.next().unwrap())
        }).unwrap();
        assert_eq!(found, Some(row));
        assert_eq!(paths, [
            format!("/data/order/{order:#x}"),
            format!("/data/orders?id={order:#x}"),
            format!("/data/orders?id={order:#x}&next_cursor=A%2B%2F%3D"),
        ]);
        for (reply, reason) in [(None, MISSING), (Some(Json::Null), MISSING), (Some(Json::object()), NO_ID)] {
            let mut replies = [reply, Some(page(vec![], "LTE="))].into_iter();
            assert_eq!(lookup(order, |_| Ok(replies.next().unwrap())).unwrap(), (None, reason));
        }
    }

    #[test]
    fn recovery_lookup_rejects_conflicts_partial_pages_and_auth_failures() {
        let order = B256::from([3; 32]);
        let row = Json::object().set("id", Json::str(format!("{order:#x}")));
        let foreign = Json::object().set("id", Json::str(format!("{:#x}", B256::from([4; 32]))));
        for replies in [
            vec![Some(foreign.clone())],
            vec![Some(Json::object().set("error", Json::str("unauthorized")))],
            vec![None, Some(page(vec![foreign], "LTE="))],
            vec![None, Some(page(vec![row.clone(), row.clone()], "LTE="))],
            vec![None, Some(page(vec![row.clone()], "x")), Some(page(vec![], "x"))],
            vec![None, Some(page(vec![row], ""))],
            vec![None, Some(page(vec![], "LTE=").set("count", Json::int(1)))],
            vec![None, None],
        ] {
            let mut replies = replies.into_iter();
            assert!(lookup(order, |_| Ok(replies.next().unwrap())).is_err());
        }
        let mut calls = 0;
        assert!(lookup(order, |_| {
            calls += 1;
            Err(invalid("read-only CLOB status 401"))
        }).is_err());
        assert_eq!(calls, 1);
    }
}
