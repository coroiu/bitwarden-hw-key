//! The persisted "Bluetooth" setting. Off means the radio is down: no
//! advertising, no connection, see
//! [`crate::platform::KeyboardOutput::set_bluetooth`]. A factory reset returns
//! it to the default.

use crate::platform::Storage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BluetoothSetting {
    pub enabled: bool,
}

impl BluetoothSetting {
    pub const STORAGE_KEY: &'static str = "ble_on";

    /// Absent or unreadable data is the default.
    #[must_use]
    pub fn load<S: Storage>(storage: &S) -> Self {
        match storage.get(Self::STORAGE_KEY).as_deref() {
            Some([0]) => Self { enabled: false },
            Some([1]) => Self { enabled: true },
            _ => Self::default(),
        }
    }

    /// # Errors
    ///
    /// Returns `S::Error` if the write fails.
    pub fn save<S: Storage>(self, storage: &mut S) -> Result<(), S::Error> {
        storage.set(Self::STORAGE_KEY, vec![u8::from(self.enabled)])
    }
}

impl Default for BluetoothSetting {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::convert::Infallible;

    use super::*;

    #[derive(Default)]
    struct Map(HashMap<String, Vec<u8>>);
    impl Storage for Map {
        type Error = Infallible;
        fn get(&self, key: &str) -> Option<Vec<u8>> {
            self.0.get(key).cloned()
        }
        fn set(&mut self, key: &str, value: Vec<u8>) -> Result<(), Infallible> {
            self.0.insert(key.to_owned(), value);
            Ok(())
        }
    }

    #[test]
    fn defaults_to_on_and_round_trips() {
        let mut storage = Map::default();
        assert!(BluetoothSetting::load(&storage).enabled);
        for enabled in [false, true] {
            BluetoothSetting { enabled }.save(&mut storage).unwrap();
            assert_eq!(BluetoothSetting::load(&storage).enabled, enabled);
        }
        storage.set(BluetoothSetting::STORAGE_KEY, vec![7]).unwrap();
        assert!(BluetoothSetting::load(&storage).enabled);
    }
}
