use samara_signals::*;

#[test]
fn test_memo_recomputes_after_tracked_read_outside_effect() {
    let price = signal(20.0f32);
    let sold = signal(6u32);
    let revenue = memo(move || (sold.get() as f32) * price.get());

    assert_eq!(revenue.get(), 120.0); // primes the memo

    price.update(|p| *p = 30.0);
    assert_eq!(revenue.get(), 180.0);

    price.update(|p| *p = 40.0);
    assert_eq!(price.get(), 40.0); // tracked read outside any effect: the trigger
    assert_eq!(revenue.get(), 240.0);

    price.update(|p| *p = 50.0);
    assert_eq!(revenue.get(), 300.0);
}
