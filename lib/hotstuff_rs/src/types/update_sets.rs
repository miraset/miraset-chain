//! Types that store updates to the App-mutable states.

use std::{
    collections::{hash_map, hash_set, HashMap, HashSet},
    hash::Hash,
};

use borsh::{BorshDeserialize, BorshSerialize};

use super::{crypto_primitives::SignatureError, data_types::Power, hybrid_signature::PqPublicKey};

/// Generic set of key-value updates that are committed when a particular block is committed.
///
/// This generic type currently forms the basis of two concrete types: [`AppStateUpdates`] and
/// [`ValidatorSetUpdates`].
///
/// # Uniqueness of Key between `inserts` and `deletes`
#[derive(Clone, BorshSerialize, BorshDeserialize)]
pub struct UpdateSet<K: Eq + Hash, V: Eq + Hash> {
    /// Insertion updates that will be committed when a `Block` is committed.
    inserts: HashMap<K, V>,

    /// Deletion updates that will be committed when a `Block` is committed.
    deletes: HashSet<K>,
}

impl<K: Eq + Hash, V: Eq + Hash> UpdateSet<K, V>
where
    K:,
{
    /// Create a new `UpdateSet` with empty `inserts` and `deletes`.
    pub fn new() -> Self {
        Self {
            inserts: HashMap::new(),
            deletes: HashSet::new(),
        }
    }

    /// Schedule the insertion of a `key`-`value` pair when the block that corresponds to this `UpdateSet`
    /// gets committed.
    ///
    /// This cancels the deletion of `key`, if it has been scheduled using [`delete`](Self::delete).
    pub fn insert(&mut self, key: K, value: V) {
        self.deletes.remove(&key);
        self.inserts.insert(key, value);
    }

    /// Schedule the deletion of `key` when the block that corresponds to this `UpdateSet` gets committed.
    ///
    /// This cancels the insertion of `key`, if it has been scheduled using [`insert`](Self::insert).
    pub fn delete(&mut self, key: K) {
        self.inserts.remove(&key);
        self.deletes.insert(key);
    }

    /// Get whether the `UpdateSet` is scheduled to insert a value to `key` when the block that corresponds
    /// to this `UpdateSet` gets committed, and if so, returns a reference to that value.
    pub fn get_insert(&self, key: &K) -> Option<&V> {
        self.inserts.get(key)
    }

    /// Check whether the `UpdateSet` is scheduled to delete `key` when the block that corresponds to this
    /// `UpdateSet` gets committed.
    pub fn contains_delete(&self, key: &K) -> bool {
        self.deletes.contains(key)
    }

    /// Get an iterator over all of the key-value pairs that this `UpdateSet` will insert.
    pub fn inserts(&self) -> hash_map::Iter<K, V> {
        self.inserts.iter()
    }

    /// Get an iterator over all of the keys that this `UpdateSet` will delete.
    pub fn deletes(&self) -> hash_set::Iter<K> {
        self.deletes.iter()
    }
}

/// Set of key-value updates committed to the App State when a block is committed.
pub type AppStateUpdates = UpdateSet<Vec<u8>, Vec<u8>>;

/// Set of updates to the validator that are applied when a block is committed.
///
/// MIRASET PATCH #24: keyed by the validator's hybrid key (inserts and deletes); the validator's
/// identity is its Ed25519 component ([`PqPublicKey::validator_id`]).
pub type ValidatorSetUpdates = UpdateSet<PqPublicKey, Power>;

/// Intermediate representation of [ValidatorSetUpdates] for safe serialization and deserialization:
/// tagged hybrid keys as bytes.
///
/// ## Rationale
///
/// See the [related section](super::validator_set::ValidatorSetBytes#rationale) about `ValidatorSetBytes`.
pub type ValidatorSetUpdatesBytes = UpdateSet<Vec<u8>, Power>;

/// Internal type used for serializing and deserializing values of type [`VerifyingKey`].
pub type VerifyingKeyBytes = [u8; 32];

impl TryFrom<ValidatorSetUpdatesBytes> for ValidatorSetUpdates {
    type Error = SignatureError;

    fn try_from(vsu_bytes: ValidatorSetUpdatesBytes) -> Result<Self, Self::Error> {
        let parse =
            |bytes: &Vec<u8>| PqPublicKey::from_bytes(bytes).map_err(|_| SignatureError::new());
        // MIRASET PATCH #24: one key per validator identity (Ed25519 component) across all
        // inserts and deletes; otherwise applying the updates would depend on iteration order.
        let mut identities = HashSet::new();
        for bytes in vsu_bytes
            .inserts()
            .map(|(key, _)| key)
            .chain(vsu_bytes.deletes())
        {
            if !identities.insert(parse(bytes)?.validator_id().to_bytes()) {
                return Err(SignatureError::new());
            }
        }
        Ok(ValidatorSetUpdates {
            inserts: vsu_bytes
                .inserts()
                .map(|(key, &power)| parse(key).map(|key| (key, power)))
                .collect::<Result<HashMap<PqPublicKey, Power>, Self::Error>>()?,

            deletes: vsu_bytes
                .deletes()
                .map(parse)
                .collect::<Result<HashSet<PqPublicKey>, Self::Error>>()?,
        })
    }
}

impl From<&ValidatorSetUpdates> for ValidatorSetUpdatesBytes {
    fn from(vsu: &ValidatorSetUpdates) -> Self {
        ValidatorSetUpdatesBytes {
            inserts: vsu
                .inserts()
                .map(|(k, v)| (k.as_bytes().to_vec(), *v))
                .collect(),

            deletes: vsu.deletes().map(|k| k.as_bytes().to_vec()).collect(),
        }
    }
}
