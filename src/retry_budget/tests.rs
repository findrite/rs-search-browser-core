use super::*;

#[test]
fn retries_consume_a_bounded_shared_reserve() {
    let budget = RetryBudget::new(RetryBudgetConfig {
        capacity: 10,
        retry_cost: 5,
        success_credit: 1,
    });
    let shared = budget.clone();

    assert!(budget.try_acquire_retry());
    assert!(shared.try_acquire_retry());
    assert!(!budget.try_acquire_retry());
    assert_eq!(budget.snapshot().available, 0);
    assert_eq!(budget.snapshot().admitted_retries, 2);
    assert_eq!(budget.snapshot().rejected_retries, 1);
}

#[test]
fn successes_replenish_only_to_the_configured_capacity() {
    let budget = RetryBudget::new(RetryBudgetConfig {
        capacity: 10,
        retry_cost: 5,
        success_credit: 2,
    });
    assert!(budget.try_acquire_retry());
    for _ in 0..20 {
        budget.record_success();
    }

    assert_eq!(budget.snapshot().available, 10);
    assert!(budget.try_acquire_retry());
}

#[test]
fn zero_capacity_disables_retries_without_panicking() {
    let budget = RetryBudget::new(RetryBudgetConfig {
        capacity: 0,
        retry_cost: 0,
        success_credit: u64::MAX,
    });

    assert!(!budget.try_acquire_retry());
    budget.record_success();
    assert_eq!(budget.snapshot().available, 0);
}

#[test]
fn concurrent_acquires_never_overdraw_the_reserve() {
    // Regression for the `try_update` -> `fetch_update` compatibility change:
    // the compare-and-swap loop must admit exactly capacity / cost retries
    // no matter how many threads race for them.
    let budget = RetryBudget::new(RetryBudgetConfig {
        capacity: 1_000,
        retry_cost: 3,
        success_credit: 0,
    });
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let budget = budget.clone();
            std::thread::spawn(move || (0..500).filter(|_| budget.try_acquire_retry()).count())
        })
        .collect();
    let admitted: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();

    assert_eq!(admitted, 333);
    let snapshot = budget.snapshot();
    assert_eq!(snapshot.available, 1);
    assert_eq!(snapshot.admitted_retries, 333);
    assert_eq!(snapshot.rejected_retries, 8 * 500 - 333);
}
