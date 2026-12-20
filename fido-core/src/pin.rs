//! The device PIN: the user verification of this authenticator.
//!
//! The record lives under the [`FidoStore`] key `pin`. Nothing here reads a
//! wall clock: every time-dependent method takes `now_ms`, a monotonic
//! millisecond count from any fixed origin (typically boot).
//!
//! Rules:
//!
//! - 4 to 8 ASCII digits;
//! - [`MAX_RETRIES`] retries. An attempt is charged, and persisted, before the
//!   PIN is compared, so cutting power cannot buy a free guess;
//! - the 3rd, 4th and 5th consecutive wrong attempts start cooldowns of 30 s,
//!   2 min and 5 min; every later wrong attempt starts 5 min again. The
//!   monotonic clock restarts with the device, so loading a record with a
//!   cooldown restarts that cooldown in full;
//! - with no retries left the PIN stays locked until [`DevicePin::reset`].
//!   Nothing is wiped automatically;
//! - a correct PIN restores all retries and opens a [`UNLOCK_WINDOW_MS`]
//!   window, which [`DevicePin::lock`] ends early. The window is never
//!   persisted.

use rand_core::CryptoRngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::store::{decode, save, FidoStore, StoreError};

pub const MIN_PIN_LEN: usize = 4;
pub const MAX_PIN_LEN: usize = 8;
/// Wrong attempts allowed before the PIN locks.
pub const MAX_RETRIES: u8 = 8;
/// How long a correct PIN keeps the device unlocked.
pub const UNLOCK_WINDOW_MS: u64 = 5 * 60 * 1000;

/// Cooldown per stage; stage 0 is no cooldown.
const COOLDOWN_MS: [u64; 4] = [0, 30 * 1000, 2 * 60 * 1000, 5 * 60 * 1000];

const PIN_KEY: &str = "pin";

/// Why a PIN operation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinError<E> {
    /// Not 4 to 8 digits. No retry is charged.
    InvalidFormat,
    /// No PIN has been set.
    NotSet,
    /// A PIN exists already; use [`DevicePin::change`].
    AlreadySet,
    /// Wrong PIN, with this many retries (at least 1) left.
    Wrong { retries_left: u8 },
    /// Attempts are refused for this long. No retry is charged.
    Cooldown { remaining_ms: u64 },
    /// No retries left, or the stored record is unreadable. Only a reset
    /// helps.
    Locked,
    /// The record could not be persisted.
    Store(StoreError<E>),
}

impl<E: std::fmt::Debug> std::fmt::Display for PinError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidFormat => f.write_str("PIN must be 4 to 8 digits"),
            Self::NotSet => f.write_str("no PIN is set"),
            Self::AlreadySet => f.write_str("a PIN is already set"),
            Self::Wrong { retries_left } => write!(f, "wrong PIN, {retries_left} tries left"),
            Self::Cooldown { remaining_ms } => {
                write!(f, "try again in {} s", remaining_ms.div_ceil(1000))
            }
            Self::Locked => f.write_str("PIN is locked"),
            Self::Store(e) => e.fmt(f),
        }
    }
}

impl<E: std::fmt::Debug> std::error::Error for PinError<E> {}

impl<E> From<StoreError<E>> for PinError<E> {
    fn from(error: StoreError<E>) -> Self {
        Self::Store(error)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Record {
    salt: [u8; 16],
    hash: [u8; 32],
    retries_left: u8,
    cooldown_stage: u8,
    locked: bool,
}

impl Record {
    fn new(pin: &str, rng: &mut impl CryptoRngCore) -> Self {
        let mut salt = [0; 16];
        rng.fill_bytes(&mut salt);
        Self {
            salt,
            hash: hash(&salt, pin),
            retries_left: MAX_RETRIES,
            cooldown_stage: 0,
            locked: false,
        }
    }

    /// The record after one more wrong attempt.
    fn charged(&self) -> Self {
        let retries_left = self.retries_left.saturating_sub(1);
        Self {
            retries_left,
            cooldown_stage: match MAX_RETRIES.saturating_sub(retries_left) {
                0..=2 => 0,
                3 => 1,
                4 => 2,
                _ => 3,
            },
            locked: retries_left == 0,
            ..self.clone()
        }
    }

    fn is_locked(&self) -> bool {
        self.locked || self.retries_left == 0
    }

    fn cooldown_ms(&self) -> u64 {
        COOLDOWN_MS[usize::from(self.cooldown_stage).min(COOLDOWN_MS.len() - 1)]
    }
}

// PoC hashing: a PIN this short is brute-forced instantly by anyone who can
// read the flash. `vpq` replaces this with a KDF.
fn hash(salt: &[u8; 16], pin: &str) -> [u8; 32] {
    Sha256::new()
        .chain_update(salt)
        .chain_update(pin.as_bytes())
        .finalize()
        .into()
}

fn check_format<E>(pin: &str) -> Result<(), PinError<E>> {
    let valid =
        (MIN_PIN_LEN..=MAX_PIN_LEN).contains(&pin.len()) && pin.bytes().all(|b| b.is_ascii_digit());
    valid.then_some(()).ok_or(PinError::InvalidFormat)
}

enum State {
    Unset,
    Set(Record),
    /// Data we cannot decode. Treated as locked, never as "no PIN", so
    /// corruption cannot be used to set a new one.
    Unreadable,
}

/// The device PIN and the unlock window it opens.
///
/// The storage is passed to each call, so it can be the one that also holds
/// the credentials. Every call must be given the same storage.
pub struct DevicePin {
    state: State,
    cooldown_until: u64,
    unlocked_until: u64,
}

impl DevicePin {
    /// Loads the record in `storage`. A stored cooldown starts over at
    /// `now_ms`.
    pub fn load(storage: &impl FidoStore, now_ms: u64) -> Self {
        let state = match storage.get(PIN_KEY) {
            None => State::Unset,
            Some(bytes) => decode(&bytes).map_or(State::Unreadable, State::Set),
        };
        let cooldown = match &state {
            State::Set(record) => record.cooldown_ms(),
            _ => 0,
        };
        Self {
            state,
            cooldown_until: now_ms.saturating_add(cooldown),
            unlocked_until: 0,
        }
    }

    #[must_use]
    pub fn is_set(&self) -> bool {
        !matches!(self.state, State::Unset)
    }

    #[must_use]
    pub fn is_locked(&self) -> bool {
        match &self.state {
            State::Unset => false,
            State::Set(record) => record.is_locked(),
            State::Unreadable => true,
        }
    }

    #[must_use]
    pub fn retries_left(&self) -> u8 {
        match &self.state {
            State::Unset => MAX_RETRIES,
            State::Set(record) => record.retries_left,
            State::Unreadable => 0,
        }
    }

    /// How long attempts are still refused; 0 if they are not.
    #[must_use]
    pub fn cooldown_remaining_ms(&self, now_ms: u64) -> u64 {
        if self.is_locked() {
            0
        } else {
            self.cooldown_until.saturating_sub(now_ms)
        }
    }

    /// Whether a correct PIN was entered within the last 5 minutes and the
    /// window was not ended since.
    #[must_use]
    pub fn is_unlocked(&self, now_ms: u64) -> bool {
        now_ms < self.unlocked_until
    }

    /// Ends the unlock window, for example on sleep.
    pub fn lock(&mut self) {
        self.unlocked_until = 0;
    }

    /// Sets the first PIN. Does not open the unlock window.
    ///
    /// # Errors
    ///
    /// [`PinError::InvalidFormat`], [`PinError::AlreadySet`], or a storage
    /// failure.
    pub fn set<S: FidoStore>(
        &mut self,
        storage: &mut S,
        pin: &str,
        rng: &mut impl CryptoRngCore,
    ) -> Result<(), PinError<S::Error>> {
        check_format(pin)?;
        if self.is_set() {
            return Err(PinError::AlreadySet);
        }
        self.write(storage, Record::new(pin, rng))
    }

    /// Checks `pin`; on success restores the retries and opens the unlock
    /// window. A wrong PIN ends an open window.
    ///
    /// # Errors
    ///
    /// [`PinError::InvalidFormat`], [`PinError::NotSet`],
    /// [`PinError::Cooldown`], [`PinError::Wrong`], [`PinError::Locked`], or
    /// a storage failure, in which case the device stays locked.
    pub fn verify<S: FidoStore>(
        &mut self,
        storage: &mut S,
        pin: &str,
        now_ms: u64,
    ) -> Result<(), PinError<S::Error>> {
        check_format(pin)?;
        let record = match &self.state {
            State::Unset => return Err(PinError::NotSet),
            State::Unreadable => return Err(PinError::Locked),
            State::Set(record) if record.is_locked() => return Err(PinError::Locked),
            State::Set(record) => record.clone(),
        };
        let remaining_ms = self.cooldown_remaining_ms(now_ms);
        if remaining_ms > 0 {
            return Err(PinError::Cooldown { remaining_ms });
        }

        // Charge the attempt first; only then look at the PIN.
        let charged = record.charged();
        self.write(storage, charged.clone())?;

        if hash(&record.salt, pin) != record.hash {
            self.lock();
            self.cooldown_until = now_ms.saturating_add(charged.cooldown_ms());
            return Err(if charged.is_locked() {
                PinError::Locked
            } else {
                PinError::Wrong {
                    retries_left: charged.retries_left,
                }
            });
        }

        let restored = Record {
            retries_left: MAX_RETRIES,
            cooldown_stage: 0,
            locked: false,
            ..record
        };
        self.write(storage, restored)?;
        self.cooldown_until = 0;
        self.unlocked_until = now_ms.saturating_add(UNLOCK_WINDOW_MS);
        Ok(())
    }

    /// Replaces the PIN. `current` is checked exactly as by
    /// [`Self::verify`], including retries, cooldowns and the unlock window.
    ///
    /// # Errors
    ///
    /// [`PinError::InvalidFormat`] for either PIN (before an attempt is
    /// charged), else as [`Self::verify`].
    pub fn change<S: FidoStore>(
        &mut self,
        storage: &mut S,
        current: &str,
        new: &str,
        now_ms: u64,
        rng: &mut impl CryptoRngCore,
    ) -> Result<(), PinError<S::Error>> {
        check_format(new)?;
        self.verify(storage, current, now_ms)?;
        self.write(storage, Record::new(new, rng))
    }

    /// Forgets the PIN, locked or not. Only for a factory reset, which must
    /// also wipe the credentials.
    ///
    /// # Errors
    ///
    /// A storage failure; the PIN then stays as it was.
    pub fn reset<S: FidoStore>(&mut self, storage: &mut S) -> Result<(), StoreError<S::Error>> {
        storage.remove(PIN_KEY).map_err(StoreError::Storage)?;
        self.state = State::Unset;
        self.cooldown_until = 0;
        self.lock();
        Ok(())
    }

    /// Persists `record`; memory only changes if that worked.
    fn write<S: FidoStore>(
        &mut self,
        storage: &mut S,
        record: Record,
    ) -> Result<(), PinError<S::Error>> {
        save(storage, PIN_KEY, &record)?;
        self.state = State::Set(record);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
