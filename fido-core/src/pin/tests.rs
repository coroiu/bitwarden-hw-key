use std::collections::HashMap;

use super::*;
use crate::rng::tests::TestRng;

const PIN: &str = "1234";
const BAD: &str = "9999";
const MIN: u64 = 60 * 1000;

#[derive(Default, Clone)]
struct MemStore {
    map: HashMap<String, Vec<u8>>,
    /// Successful writes left before every further one fails.
    writes_left: Option<usize>,
}

impl FidoStore for MemStore {
    type Error = ();

    fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.map.get(key).cloned()
    }

    fn set(&mut self, key: &str, value: Vec<u8>) -> Result<(), ()> {
        match &mut self.writes_left {
            Some(0) => return Err(()),
            Some(n) => *n -= 1,
            None => {}
        }
        self.map.insert(key.to_owned(), value);
        Ok(())
    }

    fn remove(&mut self, key: &str) -> Result<(), ()> {
        if self.writes_left == Some(0) {
            return Err(());
        }
        self.map.remove(key);
        Ok(())
    }
}

fn with_pin() -> (DevicePin, MemStore) {
    let mut store = MemStore::default();
    let mut pin = DevicePin::load(&store, 0);
    pin.set(&mut store, PIN, &mut TestRng(1)).unwrap();
    (pin, store)
}

/// `n` wrong attempts, each after any cooldown has passed. Returns the time of
/// the last one.
fn fail(pin: &mut DevicePin, store: &mut MemStore, n: usize) -> u64 {
    let mut now = 0;
    for _ in 0..n {
        now += pin.cooldown_remaining_ms(now);
        let result = pin.verify(store, BAD, now);
        assert!(matches!(
            result,
            Err(PinError::Wrong { .. } | PinError::Locked)
        ));
    }
    now
}

#[test]
fn length_and_digit_rules() {
    let mut store = MemStore::default();
    let mut pin = DevicePin::load(&store, 0);
    let mut rng = TestRng(1);
    for bad in ["", "123", "123456789", "12a4", "12 4", "١٢٣٤"] {
        assert_eq!(
            pin.set(&mut store, bad, &mut rng),
            Err(PinError::InvalidFormat),
            "{bad:?}"
        );
    }
    assert!(!pin.is_set());
    for good in ["0000", "12345678"] {
        let mut store = MemStore::default();
        let mut pin = DevicePin::load(&store, 0);
        pin.set(&mut store, good, &mut rng).unwrap();
        pin.verify(&mut store, good, 0).unwrap();
    }
}

#[test]
fn malformed_attempt_costs_no_retry() {
    let (mut pin, mut store) = with_pin();
    assert_eq!(
        pin.verify(&mut store, "12", 0),
        Err(PinError::InvalidFormat)
    );
    assert_eq!(pin.retries_left(), MAX_RETRIES);
}

#[test]
fn set_and_verify_need_the_right_state() {
    let mut store = MemStore::default();
    let mut pin = DevicePin::load(&store, 0);
    assert_eq!(pin.verify(&mut store, PIN, 0), Err(PinError::NotSet));
    pin.set(&mut store, PIN, &mut TestRng(1)).unwrap();
    assert!(!pin.is_unlocked(0));
    assert_eq!(
        pin.set(&mut store, "5678", &mut TestRng(2)),
        Err(PinError::AlreadySet)
    );
    pin.verify(&mut store, PIN, 0).unwrap();
}

#[test]
fn record_is_salted_and_holds_no_plain_pin() {
    let (_, a) = with_pin();
    let mut b = MemStore::default();
    DevicePin::load(&b, 0)
        .set(&mut b, PIN, &mut TestRng(2))
        .unwrap();
    let a: Record = decode(&a.map[PIN_KEY]).unwrap();
    let b: Record = decode(&b.map[PIN_KEY]).unwrap();
    assert_ne!(a.salt, b.salt);
    assert_ne!(a.hash, b.hash);
    let mut expected = Sha256::new();
    expected.update(a.salt);
    expected.update(PIN);
    assert_eq!(a.hash[..], expected.finalize()[..]);
}

#[test]
fn cooldowns_after_third_fourth_fifth_and_later_failures() {
    let (mut pin, mut store) = with_pin();
    let expected = [0, 0, MIN / 2, 2 * MIN, 5 * MIN, 5 * MIN, 5 * MIN];
    let mut now = 0;
    for (i, cooldown) in expected.into_iter().enumerate() {
        let left = MAX_RETRIES - 1 - u8::try_from(i).unwrap();
        assert_eq!(
            pin.verify(&mut store, BAD, now),
            Err(PinError::Wrong { retries_left: left })
        );
        assert_eq!(
            pin.cooldown_remaining_ms(now),
            cooldown,
            "failure {}",
            i + 1
        );
        now += cooldown;
    }
}

#[test]
fn cooldown_refuses_even_the_right_pin_for_free() {
    let (mut pin, mut store) = with_pin();
    let now = fail(&mut pin, &mut store, 3);
    let before = store.map.clone();
    assert_eq!(
        pin.verify(&mut store, PIN, now + MIN / 2 - 1),
        Err(PinError::Cooldown { remaining_ms: 1 })
    );
    assert_eq!(pin.retries_left(), 5);
    assert_eq!(store.map, before);
    pin.verify(&mut store, PIN, now + MIN / 2).unwrap();
}

#[test]
fn eighth_failure_locks_until_reset_without_wiping() {
    let (mut pin, mut store) = with_pin();
    store.map.insert("c00".into(), vec![1]);
    let now = fail(&mut pin, &mut store, 7);
    assert!(!pin.is_locked());
    let now = now + 5 * MIN;
    assert_eq!(pin.verify(&mut store, BAD, now), Err(PinError::Locked));
    assert!(pin.is_locked());
    assert_eq!(pin.retries_left(), 0);
    assert_eq!(pin.cooldown_remaining_ms(now), 0);

    let mut reloaded = DevicePin::load(&store, 0);
    assert!(reloaded.is_locked());
    assert_eq!(
        reloaded.verify(&mut store, PIN, 100 * MIN),
        Err(PinError::Locked)
    );
    assert_eq!(
        reloaded.change(&mut store, PIN, "5678", 100 * MIN, &mut TestRng(3)),
        Err(PinError::Locked)
    );
    assert_eq!(
        reloaded.set(&mut store, "5678", &mut TestRng(3)),
        Err(PinError::AlreadySet)
    );
    assert_eq!(store.map["c00"], vec![1]);

    reloaded.reset(&mut store).unwrap();
    assert!(!reloaded.is_set());
    assert!(!store.map.contains_key(PIN_KEY));
    assert!(!DevicePin::load(&store, 0).is_set());
}

#[test]
fn retries_persist_across_reload() {
    let (mut pin, mut store) = with_pin();
    fail(&mut pin, &mut store, 2);
    let reloaded = DevicePin::load(&store, 0);
    assert_eq!(reloaded.retries_left(), 6);
    assert_eq!(reloaded.cooldown_remaining_ms(0), 0);
}

#[test]
fn reload_during_cooldown_keeps_the_cooldown() {
    let (mut pin, mut store) = with_pin();
    fail(&mut pin, &mut store, 4);
    // A reboot: the clock starts again near zero.
    let mut reloaded = DevicePin::load(&store, 500);
    assert_eq!(reloaded.retries_left(), 4);
    assert_eq!(reloaded.cooldown_remaining_ms(500), 2 * MIN);
    assert_eq!(
        reloaded.verify(&mut store, PIN, 500),
        Err(PinError::Cooldown {
            remaining_ms: 2 * MIN
        })
    );
    reloaded.verify(&mut store, PIN, 500 + 2 * MIN).unwrap();
}

#[test]
fn correct_pin_restores_retries_and_clears_the_cooldown() {
    let (mut pin, mut store) = with_pin();
    let now = fail(&mut pin, &mut store, 5) + 5 * MIN;
    pin.verify(&mut store, PIN, now).unwrap();
    assert_eq!(pin.retries_left(), MAX_RETRIES);
    let reloaded = DevicePin::load(&store, 0);
    assert_eq!(reloaded.retries_left(), MAX_RETRIES);
    assert_eq!(reloaded.cooldown_remaining_ms(0), 0);
}

#[test]
fn unlock_window_lasts_five_minutes_by_default_and_can_end_early() {
    let (mut pin, mut store) = with_pin();
    pin.verify(&mut store, PIN, 1000).unwrap();
    assert!(pin.is_unlocked(1000));
    assert!(pin.is_unlocked(1000 + 5 * MIN - 1));
    assert!(!pin.is_unlocked(1000 + 5 * MIN));

    pin.verify(&mut store, PIN, 1000).unwrap();
    pin.lock();
    assert!(!pin.is_unlocked(1000));

    pin.verify(&mut store, PIN, 1000).unwrap();
    assert!(!DevicePin::load(&store, 1000).is_unlocked(1000));
    assert_eq!(
        pin.verify(&mut store, BAD, 2000),
        Err(PinError::Wrong { retries_left: 7 })
    );
    assert!(!pin.is_unlocked(2000));
}

#[test]
fn change_requires_the_current_pin() {
    let (mut pin, mut store) = with_pin();
    let mut rng = TestRng(9);
    assert_eq!(
        pin.change(&mut store, BAD, "5678", 0, &mut rng),
        Err(PinError::Wrong { retries_left: 7 })
    );
    assert_eq!(
        pin.change(&mut store, PIN, "56", 0, &mut rng),
        Err(PinError::InvalidFormat)
    );
    assert_eq!(pin.retries_left(), 7);
    pin.change(&mut store, PIN, "5678", 0, &mut rng).unwrap();

    let mut reloaded = DevicePin::load(&store, 0);
    assert_eq!(reloaded.retries_left(), MAX_RETRIES);
    assert_eq!(
        reloaded.verify(&mut store, PIN, 0),
        Err(PinError::Wrong { retries_left: 7 })
    );
    reloaded.verify(&mut store, "5678", 0).unwrap();
}

#[test]
fn attempt_is_not_judged_unless_it_was_persisted() {
    let (mut pin, mut store) = with_pin();
    store.writes_left = Some(0);
    for guess in [PIN, BAD] {
        assert_eq!(
            pin.verify(&mut store, guess, 0),
            Err(PinError::Store(StoreError::Storage(())))
        );
    }
    assert!(!pin.is_unlocked(0));
    assert_eq!(pin.retries_left(), MAX_RETRIES);
}

#[test]
fn power_cut_after_the_charge_leaves_the_attempt_spent() {
    let (mut pin, mut store) = with_pin();
    fail(&mut pin, &mut store, 2);
    store.writes_left = Some(1);
    // Right PIN, but restoring the retries fails.
    assert_eq!(
        pin.verify(&mut store, PIN, 0),
        Err(PinError::Store(StoreError::Storage(())))
    );
    assert!(!pin.is_unlocked(0));
    let reloaded = DevicePin::load(&store, 0);
    assert_eq!(reloaded.retries_left(), 5);
    assert_eq!(reloaded.cooldown_remaining_ms(0), MIN / 2);
}

#[test]
fn unreadable_record_is_locked_not_unset() {
    let mut store = MemStore::default();
    for bytes in [vec![], vec![0xff, 0x00]] {
        store.map.insert(PIN_KEY.into(), bytes.clone());
        let mut pin = DevicePin::load(&store, 0);
        assert!(pin.is_set() && pin.is_locked());
        assert_eq!(pin.verify(&mut store, PIN, 0), Err(PinError::Locked));
        assert_eq!(
            pin.set(&mut store, PIN, &mut TestRng(1)),
            Err(PinError::AlreadySet)
        );
        assert_eq!(store.map[PIN_KEY], bytes);
    }
}

#[test]
fn failed_reset_keeps_the_pin() {
    let (mut pin, mut store) = with_pin();
    store.writes_left = Some(0);
    assert!(pin.reset(&mut store).is_err());
    assert!(pin.is_set());
}
