//! Read-only management projection of the authoritative economic state.
use super::*;
pub(super) fn query(rt: &Runtime, req: &Json) -> Result<Json> {
    let section = req.str_field("section")?;
    let run = req.get("run");
    let run_row = if let Some(binding) = run {
        Some(lifecycle::bound_run(rt, req.str_field("strategy_id")?, binding)?)
    } else {
        None
    };
    let with_run = |reply: Json| match run {
        Some(binding) => reply.set("run", binding.clone()),
        None => reply,
    };
    if section == "market" {
        let manager = rt
            .lifecycle
            .as_ref()
            .ok_or(EconError::Unsupported("Paper management disabled"))?;
        let alias = req.get("alias").and_then(Json::as_str);
        let venue = req.get("venue").and_then(Json::as_str);
        let instrument = req.get("instrument").and_then(Json::as_str);
        let product = req.get("product").and_then(Json::as_str);
        if let Some(row) = run_row {
            let execution = row.get("execution_scope").unwrap();
            if alias.is_some() || [("venue", venue), ("product", product), ("instrument", instrument)]
                .iter().any(|(field, requested)| requested.is_none() || *requested != execution.get(field).and_then(Json::as_str))
            {
                return Err(EconError::InvalidInput("RUN_MARKET_MISMATCH".into()));
            }
        }
        let facts = manager
            .latest
            .iter()
            .filter(|(id, value)| {
                alias.is_none_or(|a| a == id.as_str())
                    && venue.is_none_or(|v| v == value.binding.venue.as_str())
                    && instrument.is_none_or(|i| i == value.binding.instrument.as_str())
                    && product.is_none_or(|p| p == value.binding.product.as_str())
            })
            .map(|(_, v)| v.to_json())
            .collect();
        let books = if alias.is_none() && product.is_none_or(|p| p == rt.config.product.as_str()) {
            rt.execution_books
                .values()
                .filter(|book| {
                    venue.is_none_or(|v| v == book.venue.as_str())
                        && instrument.is_none_or(|i| i == book.instrument.as_str())
                })
                .map(MarketCut::to_json)
                .collect()
        } else {
            vec![]
        };
        return Ok(with_run(Json::object()
            .set("status", Json::str("OK"))
            .set("facts", Json::array(facts))
            .set("execution_books", Json::array(books))
            .set(
                "sources",
                Json::array(
                    rt.reader_sources
                        .values()
                        // Omit account-wide subscription details from run-scoped queries.
                        .map(|reader| reader.to_json(None))
                        .collect(),
                ),
            )));
    }
    let id = StrategyId::new(req.str_field("strategy_id")?)?;
    if !lifecycle::managed(rt, id.as_str()) {
        return Err(EconError::InvalidInput("NOT_AUTHORIZED_STRATEGY".into()));
    }
    if let Some(row) = run_row {
        if section == "binding" {
            let instrument = row.get("execution_scope").and_then(|scope| scope.get("instrument")).and_then(Json::as_str);
            let instrument = instrument.map(InstrumentId::new).transpose()?;
            let base = instrument.as_ref().and_then(|symbol| rt.core().instrument_base(symbol));
            return Ok(with_run(Json::object().set("status", Json::str("OK"))
                .set("mode", Json::str("PAPER"))
                .set("strategy_id", Json::str(id.as_str()))
                .set("section", Json::str(section))
                .set("quantity_unit", base.map(|asset| Json::str(asset.as_str())).unwrap_or(Json::Null))
                .set("price_unit", Json::str(rt.core().config().quote.as_str()))
                .set("exclusive_ledger", Json::Bool(lifecycle::has_exclusive_ledger(rt, id.as_str(), row)))));
        }
        if !matches!(section, "risk" | "exceptions") && !lifecycle::has_exclusive_ledger(rt, id.as_str(), row) {
            return Err(EconError::InvalidInput("RUN_LEDGER_SHARED".into()));
        }
    }
    if section == "decisions" {
        let version = req.get("strategy_version").map(|_| req.str_field("strategy_version")).transpose()?;
        if let (Some(row), Some(version)) = (run_row, version) {
            if row.str_field("strategy_version")? != version {
                return Err(EconError::InvalidInput("RUN_IDENTITY_MISMATCH".into()));
            }
        }
        return lifecycle::trace_source(rt, id.as_str(), version);
    }
    let book = rt
        .core()
        .ledger()
        .strategy(&id)
        .ok_or_else(|| EconError::InvalidInput("STRATEGY_NOT_FOUND".into()))?;
    let derivatives = || {
        rt.core()
            .perp()
            .strategies()
            .find(|(owner, _)| *owner == &id)
            .into_iter()
            .flat_map(|(_, by_instrument)| by_instrument.values())
    };
    let offset = req.int_field("offset")?;
    let limit = req.int_field("limit")?;
    if offset < 0 || !(1..=100).contains(&limit) {
        return Err(EconError::InvalidInput("invalid page".into()));
    }
    let mut more = false;
    let payload = match section {
        "assets" => book.assets.to_state_json(),
        "positions" => {
            let spot = book
                .lots
                .iter()
                .cloned()
                .map(|lot| lot.to_state_json().set("product", Json::str(if rt.config.product == myrmeon_core::ids::Product::PredictionClaim { "PREDICTION_CLAIM" } else { "SPOT" })));
            let perpetual =
                derivatives().map(|p| p.to_state_json().set("product", Json::str("PERPETUAL")));
            let mut rows: Vec<_> = spot
                .chain(perpetual)
                .skip(offset as usize)
                .take(limit as usize + 1)
                .collect();
            more = rows.len() > limit as usize;
            rows.truncate(limit as usize);
            Json::array(rows)
        }
        "fees" => Json::object()
            .set("quote_asset", Json::str(&rt.config.quote))
            .set("quote_fees", Json::str(book.fees_paid.to_canonical()))
            .set(
                "non_quote_fees",
                Json::array(
                    book.non_quote_fees
                        .iter()
                        .map(|(asset, amount)| {
                            Json::object()
                                .set("asset", Json::str(asset.as_str()))
                                .set("amount", Json::str(amount.to_canonical()))
                        })
                        .collect(),
                ),
            ),
        "performance" => {
            let (orders, fills, unresolved, unknown) = rt.core().orders()
                .filter(|(_, order)| order.strategy == id)
                .fold((0, 0, 0, 0), |(orders, fills, unresolved, unknown), (_, order)| {
                    (
                        orders + 1,
                        fills + order.fills.len() as i64,
                        unresolved + i64::from(order.is_open() || !order.terminal_fills_complete()),
                        unknown + i64::from(order.state.as_str() == "UNKNOWN"),
                    )
                });
            rt.core().realized_performance(&id)?
                .set(
                    "lifetime_bought",
                    Json::str(book.lifetime_bought.to_canonical()),
                )
                .set(
                    "lifetime_sold",
                    Json::str(book.lifetime_sold.to_canonical()),
                )
                .set(
                    "execution_metrics",
                    Json::object()
                        .set("orders", Json::int(orders))
                        .set("fills", Json::int(fills))
                        .set("unresolved_orders", Json::int(unresolved))
                        .set("unknown_orders", Json::int(unknown)),
                )
        }
        "orders" | "fills" => {
            let orders = rt.core().orders().filter(|(_, order)| order.strategy == id);
            let mut rows: Vec<Json> = if section == "orders" {
                orders
                    .skip(offset as usize)
                    .take(limit as usize + 1)
                    .map(|(_, order)| {
                        let mut summary = order.to_state_json();
                        if let Json::Object(fields) = &mut summary {
                            fields.remove("fills");
                        }
                        summary
                    })
                    .collect()
            } else {
                orders
                    .flat_map(|(id, order)| {
                        order
                            .fills
                            .iter()
                            .map(move |fill| (id, &order.instrument, fill))
                    })
                    .skip(offset as usize)
                    .take(limit as usize + 1)
                    .map(|(id, instrument, fill)| {
                        fill.to_state_json()
                            .set("order_id", Json::str(id.hex()))
                            .set("instrument", Json::str(instrument.as_str()))
                    })
                    .collect()
            };
            more = rows.len() > limit as usize;
            rows.truncate(limit as usize);
            Json::array(rows)
        }
        "risk" => {
            let limits = &rt.config.limits;
            Json::object()
                .set("risk_domain", Json::str(&rt.config.risk_domain))
                .set("account", Json::str(&rt.config.account))
                .set("quote_asset", Json::str(&rt.config.quote))
                .set(
                    "configured_allocations",
                    Json::array(
                        rt.config.allocations.iter()
                            .filter(|(strategy, _, _)| strategy == id.as_str())
                            .map(|(_, asset, amount)| {
                                Json::object()
                                    .set("asset", Json::str(asset))
                                    .set("amount", Json::str(amount.to_canonical()))
                            })
                            .collect(),
                    ),
                )
                .set("max_open_orders", Json::int(limits.max_open_orders as i64))
                .set(
                    "max_order_notional",
                    Json::str(limits.max_order_notional.to_canonical()),
                )
                .set(
                    "min_order_notional",
                    Json::str(limits.min_order_notional.to_canonical()),
                )
                .set(
                    "max_in_flight_notional",
                    Json::str(limits.max_in_flight_notional.to_canonical()),
                )
                .set(
                    "max_position_notional",
                    Json::str(limits.max_position_notional.to_canonical()),
                )
                .set(
                    "max_account_position_notional",
                    Json::str(limits.max_account_position_notional.to_canonical()),
                )
                .set("risk_contract_version",Json::str(&rt.config.risk_contract_version))
                .set(
                    "domain_cap",
                    Json::str(rt.config.capital.cap.to_canonical()),
                )
                .set(
                    "strategy_stopped",
                    Json::Bool(rt.gateway.is_strategy_stopped(&id)),
                )
        }
        "exceptions" => Json::object()
            .set("gateway_transport", Json::str(super::gateway_state(rt)))
            .set("recovery_diagnostics", rt.restore.diagnostics.clone().unwrap_or(Json::Null))
            .set("restore_reason", Json::str(&rt.restore.reason))
            .set(
                "journal_backpressure",
                Json::Bool(journal_admission_blocked(rt)),
            )
            .set(
                "lane_admission_rejects",
                lane_status_json(rt)
                    .get("admission_rejects")
                    .cloned()
                    .unwrap_or_else(Json::object),
            )
            .set("gateway_stopped", Json::Bool(rt.gateway.is_stopped()))
            .set(
                "strategy_stopped",
                Json::Bool(rt.gateway.is_strategy_stopped(&id)),
            )
            .set(
                "economic_restore_complete",
                Json::Bool(rt.economic_restore_complete),
            ),
        _ => return Err(EconError::InvalidInput("UNKNOWN_VIEW".into())),
    };
    let payload = if matches!(section, "performance" | "risk" | "exceptions") {
        super::paper_margin::qualify(rt, payload)
    } else { payload };
    Ok(with_run(Json::object()
        .set("schema", Json::str("myrmeon-paper-view/1"))
        .set("status", Json::str("OK"))
        .set("mode", Json::str("PAPER"))
        .set("strategy_id", Json::str(id.as_str()))
        .set("section", Json::str(section))
        .set(
            "financial_revision",
            Json::int(rt.core().financial_revision() as i64),
        )
        .set("data", payload)
        .set(
            "next_offset",
            if more {
                Json::int(offset + limit)
            } else {
                Json::Null
            },
        )))
}
