use super::*;
use myrmeon_core::capital::{CapitalAction, CapitalCommand};

fn mismatch() -> EconError {
    unavailable("HISTORY_ORDER_IDENTITY_MISMATCH")
}

/// Read the original terms, including the grant in force at activation.
/// The current book may already have a new contract or a renewed grant.
pub(super) fn activation(event: &DomainEvent) -> Result<CapitalOrderOwnership> {
    let command = CapitalCommand::from_json(event.payload.get("command").ok_or_else(mismatch)?)?;
    let CapitalAction::ActivateContract { grant, contract } = command.action else {
        return Err(mismatch());
    };
    Ok(CapitalOrderOwnership {
        grant,
        strategy: contract.strategy,
        allocation_id: contract.allocation_id,
        contract_id: contract.contract_id,
        generation: contract.generation,
        execution_id: contract.execution_id,
    })
}

/// Both directions matter. A page must neither include a successor's order
/// nor claim zero when the interval omitted an original order. Read fills
/// from the entire replay by ID, without a cutoff at the next activation.
pub(super) fn verify<'a>(
    expected: &CapitalOrderOwnership,
    installed: &[LogicalOrderId],
    replayed: impl Iterator<
        Item = (
            &'a LogicalOrderId,
            &'a OrderEntry,
            Option<&'a CapitalOrderOwnership>,
        ),
    >,
) -> Result<()> {
    let mut pending: BTreeSet<_> = installed.iter().copied().collect();
    if pending.len() != installed.len() {
        return Err(mismatch());
    }
    for (id, order, binding) in replayed {
        let selected = pending.remove(id);
        let claims_contract = binding.is_some_and(|b| b.contract_id == expected.contract_id);
        if selected || claims_contract {
            if !selected
                || order.id != *id
                || order.strategy != expected.strategy
                || binding != Some(expected)
            {
                return Err(mismatch());
            }
        } else if order.strategy == expected.strategy
            && binding.is_none_or(|b| b.strategy != order.strategy)
        {
            // An unbound order in this strategy cannot safely be assigned to
            // either side of a replacement.
            return Err(mismatch());
        }
    }
    if !pending.is_empty() {
        return Err(mismatch());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::order_metrics_tests::fixture_order;
    use myrmeon_core::{capital::CapitalGrantRef, oms::OrderState};

    fn binding(id: &str, generation: u64) -> CapitalOrderOwnership {
        CapitalOrderOwnership {
            grant: CapitalGrantRef {
                grant_id: "grant".into(),
                generation: 1,
            },
            strategy: StrategyId::new("fixture-strategy").unwrap(),
            allocation_id: "one-book".into(),
            contract_id: id.into(),
            generation,
            execution_id: None,
        }
    }

    #[test]
    fn x01_reused_book_requires_exact_original_order_set_before_paging() {
        let a = binding("original", 1);
        let b = binding("replacement", 2);
        let first = fixture_order(1, OrderState::Filled);
        let next = fixture_order(2, OrderState::Acked);
        let replayed = [(&next.id, &next, Some(&b)), (&first.id, &first, Some(&a))];
        assert!(verify(&a, &[first.id], replayed.into_iter()).is_ok());
        assert!(verify(&b, &[next.id], replayed.into_iter()).is_ok());
        for ids in [
            &[][..],
            &[first.id, next.id],
            &[next.id],
            &[first.id, first.id],
        ] {
            assert!(verify(&a, ids, replayed.into_iter()).is_err());
        }
        assert!(verify(&a, &[first.id], replayed.into_iter().take(1)).is_err());
        assert!(verify(&a, &[], replayed.into_iter().take(1)).is_ok());
    }

    #[test]
    fn x01_missing_or_contradictory_binding_cannot_borrow_strategy_identity() {
        let expected = binding("original", 1);
        let order = fixture_order(1, OrderState::PartiallyFilled);
        let check = |binding| {
            verify(
                &expected,
                &[order.id],
                std::iter::once((&order.id, &order, binding)),
            )
        };
        assert!(check(None).is_err());
        assert!(verify(&expected, &[], std::iter::once((&order.id, &order, None))).is_err());
        let mut changed = vec![expected.clone(); 7];
        changed[0].grant.grant_id = "another-grant".into();
        changed[1].grant.generation += 1;
        changed[2].strategy = StrategyId::new("other").unwrap();
        changed[3].allocation_id = "other-book".into();
        changed[4].contract_id = "replacement".into();
        changed[5].generation += 1;
        changed[6].execution_id = Some("execution".into());
        for binding in &changed {
            assert!(check(Some(binding)).is_err(), "{binding:?}");
        }
    }
}
