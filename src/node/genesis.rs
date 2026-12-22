//! Devnet genesis file: chain identity, static validator set with peer addresses, and funded
//! accounts. Every validator must start from a byte-identical genesis file.

use crate::core::network::parse_hex32;
use crate::core::types::{NetworkId, ProtocolParams};
use crate::crypto::PqPublicKey;
use ed25519_dalek::VerifyingKey;
use hotstuff_rs::block_tree::pluggables::KVGet;
use hotstuff_rs::types::data_types::Power;
use hotstuff_rs::types::validator_set::ValidatorSet;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

/// Upper bound that keeps total power far below `hotstuff_rs`'s `u128::MAX / 2` limit and
/// leaves room for future reconfiguration.
const MAX_VALIDATOR_POWER: u64 = 1_000_000;
const MAX_VALIDATORS: usize = 128;
/// Most the genesis balances may add up to. Execution refuses a credit that overflows, so a
/// supply near `u64::MAX` could make an epoch impossible to close; half the range is left for
/// epoch rewards.
const MAX_GENESIS_SUPPLY: u64 = u64::MAX / 2;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GenesisValidator {
    /// Hex-encoded tagged hybrid Ed25519 + ML-DSA-65 public key (1 985 bytes, vault ADR-0018
    /// item 5). Its Ed25519 component is the validator's identity on the P2P network.
    pub pubkey: String,
    pub power: u64,
    /// `host:port` of the validator's P2P listener, resolvable by every other validator.
    pub p2p_addr: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GenesisAccount {
    pub address: String,
    pub balance: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GenesisConfig {
    pub chain_id: u64,
    /// 32 random bytes as hex, distinct per launch (`devnet-init` draws them from a CSPRNG).
    /// Required: two genesis files identical in every other field still name two networks.
    /// Not a secret; it is an input of the network id.
    pub genesis_salt: String,
    pub validators: Vec<GenesisValidator>,
    pub accounts: Vec<GenesisAccount>,
    /// Receipt coordinators, governance keys, price and reward budget (TODO 8.5.1). Absent:
    /// no coordinator or governance key, so no receipt settles and no epoch closes.
    #[serde(default)]
    pub protocol: ProtocolParams,
}

impl GenesisConfig {
    /// Read and validate a genesis file.
    pub fn load(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read genesis {}: {e}", path.display()))?;
        let genesis: Self = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid genesis {}: {e}", path.display()))?;
        genesis.validate()?;
        Ok(genesis)
    }

    /// Structural validation; fails closed on anything ambiguous.
    pub fn validate(&self) -> Result<(), String> {
        if self.chain_id == 0 {
            return Err("genesis chain_id must be non-zero".into());
        }
        if self.salt()? == [0u8; 32] {
            return Err("genesis_salt must not be all zeros".into());
        }
        if self.validators.is_empty() || self.validators.len() > MAX_VALIDATORS {
            return Err(format!("genesis must list 1..={MAX_VALIDATORS} validators"));
        }
        let mut identities = BTreeSet::new();
        for validator in &self.validators {
            let key = parse_pubkey(&validator.pubkey)?;
            // Identity is the Ed25519 component: two keys sharing it would be one validator.
            if !identities.insert(key.ed25519_bytes()) {
                return Err(format!(
                    "duplicate validator identity {}",
                    short(&validator.pubkey)
                ));
            }
            if validator.power == 0 || validator.power > MAX_VALIDATOR_POWER {
                return Err(format!(
                    "validator {} power must be in 1..={MAX_VALIDATOR_POWER}",
                    short(&validator.pubkey)
                ));
            }
            validate_host_port(&validator.p2p_addr)?;
        }
        self.protocol.validate()?;
        // Separate roles (ADR-0007): a validator key is never a coordinator or governance key,
        // not even as the Ed25519 half of a hybrid authority key.
        for key in self
            .protocol
            .coordinators
            .iter()
            .chain(&self.protocol.governance)
        {
            let ed25519 = PqPublicKey::from_hex(key)
                .map_err(|e| format!("invalid protocol authority key: {e}"))?
                .ed25519_bytes();
            if let Some(validator) = self
                .validators
                .iter()
                .find(|v| parse_pubkey(&v.pubkey).is_ok_and(|key| key.ed25519_bytes() == ed25519))
            {
                return Err(format!(
                    "validator key {} cannot also be a protocol authority",
                    short(&validator.pubkey)
                ));
            }
        }
        let mut addresses = BTreeSet::new();
        let mut supply = 0u64;
        for account in &self.accounts {
            if account.address.trim().is_empty() || account.address.trim() != account.address {
                return Err(format!("invalid account address '{}'", account.address));
            }
            if !addresses.insert(account.address.as_str()) {
                return Err(format!("duplicate account {}", account.address));
            }
            supply = supply
                .checked_add(account.balance)
                .filter(|total| *total <= MAX_GENESIS_SUPPLY)
                .ok_or_else(|| {
                    format!("genesis balances must add up to at most {MAX_GENESIS_SUPPLY}")
                })?;
        }
        Ok(())
    }

    /// `(hybrid key, power)` pairs for `init_genesis`.
    pub fn validator_powers(&self) -> Result<Vec<(PqPublicKey, u64)>, String> {
        self.validators
            .iter()
            .map(|v| Ok((parse_pubkey(&v.pubkey)?, v.power)))
            .collect()
    }

    /// `(address, balance)` pairs for `init_genesis`.
    pub fn initial_accounts(&self) -> Vec<(&str, u64)> {
        self.accounts
            .iter()
            .map(|a| (a.address.as_str(), a.balance))
            .collect()
    }

    /// Genesis state commitment (accounts, protocol parameters, epoch 0). It does not cover
    /// the chain id, the validators or the salt; the network id does.
    pub fn state_commitment(&self) -> [u8; 32] {
        crate::node::genesis_state_commitment_with_params(&self.initial_accounts(), &self.protocol)
    }

    /// The parsed `genesis_salt`.
    pub fn salt(&self) -> Result<[u8; 32], String> {
        parse_hex32(&self.genesis_salt).map_err(|e| format!("invalid genesis_salt: {e}"))
    }

    /// The network id every signature on this network binds (network-binding proposal).
    pub fn network_id(&self) -> Result<NetworkId, String> {
        Ok(NetworkId::derive(
            self.chain_id,
            &self.salt()?,
            &self.validator_powers()?,
            &self.state_commitment(),
        ))
    }

    /// P2P address table for every validator other than `local`.
    pub fn peer_addresses(
        &self,
        local: &VerifyingKey,
    ) -> Result<HashMap<VerifyingKey, String>, String> {
        let mut peers = HashMap::new();
        for validator in &self.validators {
            let key = parse_pubkey(&validator.pubkey)?.validator_id();
            if key != *local {
                peers.insert(key, validator.p2p_addr.clone());
            }
        }
        Ok(peers)
    }

    /// Every validator's hybrid key by identity: the only keys transport attestations are
    /// checked against.
    pub fn validator_keys(&self) -> Result<HashMap<VerifyingKey, PqPublicKey>, String> {
        Ok(self
            .validator_powers()?
            .into_iter()
            .map(|(key, _)| (key.validator_id(), key))
            .collect())
    }

    /// Whether `key` is a genesis validator's identity.
    pub fn is_validator(&self, key: &VerifyingKey) -> bool {
        self.validator_powers()
            .map(|set| set.iter().any(|(k, _)| k.validator_id() == *key))
            .unwrap_or(false)
    }

    /// Fail closed if an existing store's committed validator set differs from this genesis.
    /// Only meaningful while validator reconfiguration is disabled (TODO 8.3.3).
    pub fn verify_store_validator_set<G: KVGet>(&self, store: &G) -> Result<(), String> {
        let stored = store
            .committed_validator_set()
            .map_err(|e| format!("cannot read stored validator set: {e:?}"))?;
        let mut expected = ValidatorSet::new();
        for (key, power) in self.validator_powers()? {
            expected.put(&key, Power::new(power));
        }
        if stored != expected {
            return Err("stored validator set does not match the genesis file".into());
        }
        Ok(())
    }
}

/// Parse a hex-encoded hybrid validator key.
pub fn parse_pubkey(hex_key: &str) -> Result<PqPublicKey, String> {
    PqPublicKey::from_hex(hex_key)
        .map_err(|e| format!("invalid validator pubkey '{}': {e}", short(hex_key)))
}

/// The start of a hex key, for messages (a hybrid key is 3 970 characters).
fn short(hex_key: &str) -> &str {
    hex_key.get(..16).unwrap_or(hex_key)
}

/// Validate `host:port` syntax without resolving it (resolution happens at connect time).
pub fn validate_host_port(address: &str) -> Result<(), String> {
    match address.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.parse::<u16>().is_ok_and(|p| p != 0) => {
            Ok(())
        }
        _ => Err(format!("invalid address '{address}', expected host:port")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::PqSigningKey;
    use crate::node::init_genesis_with_chain_id;
    use crate::storage::MemKVStore;

    /// The hybrid key of `seed`: validators and protocol authorities use the same kind.
    fn authority(seed: u8) -> String {
        pubkey(seed)
    }

    fn pubkey(seed: u8) -> String {
        PqSigningKey::from_seed(&[seed; 32]).public_key().to_hex()
    }

    fn sample() -> GenesisConfig {
        GenesisConfig {
            chain_id: 1337,
            genesis_salt: "5a".repeat(32),
            validators: (1..=3)
                .map(|i| GenesisValidator {
                    pubkey: pubkey(i),
                    power: 100,
                    p2p_addr: format!("node{i}:9948"),
                })
                .collect(),
            accounts: vec![GenesisAccount {
                address: pubkey(9),
                balance: 1_000,
            }],
            protocol: ProtocolParams::default(),
        }
    }

    #[test]
    fn test_genesis_accepts_valid_and_round_trips() {
        let genesis = sample();
        assert!(genesis.validate().is_ok());
        let json = serde_json::to_string(&genesis).unwrap();
        assert_eq!(
            serde_json::from_str::<GenesisConfig>(&json).unwrap(),
            genesis
        );

        let local = parse_pubkey(&pubkey(1)).unwrap().validator_id();
        let peers = genesis.peer_addresses(&local).unwrap();
        assert_eq!(peers.len(), 2);
        assert!(!peers.contains_key(&local));
        assert!(genesis.is_validator(&local));
        let outsider = parse_pubkey(&pubkey(9)).unwrap().validator_id();
        assert!(!genesis.is_validator(&outsider));
        let keys = genesis.validator_keys().unwrap();
        assert_eq!(keys.len(), 3);
        assert_eq!(keys[&local], parse_pubkey(&pubkey(1)).unwrap());
    }

    #[test]
    fn test_genesis_rejects_invalid_configurations() {
        let mutations: Vec<fn(&mut GenesisConfig)> = vec![
            |g| g.chain_id = 0,
            |g| g.validators.clear(),
            |g| g.validators[1].pubkey = g.validators[0].pubkey.clone(),
            |g| g.validators[0].pubkey = "zz".into(),
            |g| g.validators[0].power = 0,
            |g| g.validators[0].power = MAX_VALIDATOR_POWER + 1,
            |g| g.validators[0].p2p_addr = "node1".into(),
            |g| g.validators[0].p2p_addr = ":9948".into(),
            |g| g.validators[0].p2p_addr = "node1:0".into(),
            |g| g.accounts.push(g.accounts[0].clone()),
            |g| g.accounts[0].address = " padded".into(),
            |g| g.accounts[0].balance = MAX_GENESIS_SUPPLY + 1,
            |g| {
                g.accounts[0].balance = u64::MAX;
                g.accounts.push(GenesisAccount {
                    address: pubkey(10),
                    balance: 1,
                });
            },
            |g| g.genesis_salt = "00".repeat(32),
            |g| g.genesis_salt = "5a".repeat(31),
            |g| g.genesis_salt = "zz".repeat(32),
        ];
        for (index, mutate) in mutations.into_iter().enumerate() {
            let mut genesis = sample();
            mutate(&mut genesis);
            assert!(
                genesis.validate().is_err(),
                "mutation {index} should be rejected"
            );
        }
        assert!(
            serde_json::from_str::<GenesisConfig>(
                r#"{"chain_id":1,"validators":[],"accounts":[],"extra":1}"#
            )
            .is_err()
        );
    }

    /// Approved decision D2: the salt is required; a genesis file without one is refused.
    #[test]
    fn test_a_genesis_file_without_a_salt_is_refused() {
        let mut json = serde_json::to_value(sample()).unwrap();
        json.as_object_mut().unwrap().remove("genesis_salt");
        let err = serde_json::from_value::<GenesisConfig>(json)
            .unwrap_err()
            .to_string();
        assert!(err.contains("genesis_salt"), "{err}");
    }

    /// Two networks from one template (same chain id, keys, accounts and parameters) differ
    /// only by salt, and so have different network ids; validators and chain id count too.
    #[test]
    fn test_network_id_separates_networks_that_share_a_template() {
        let genesis = sample();
        let id = genesis.network_id().unwrap();
        let mut relaunch = sample();
        relaunch.genesis_salt = "a5".repeat(32);
        assert_eq!(relaunch.state_commitment(), genesis.state_commitment());
        assert_ne!(relaunch.network_id().unwrap(), id);
        let mut validators = sample();
        validators.validators[2].power = 50;
        assert_eq!(validators.state_commitment(), genesis.state_commitment());
        assert_ne!(validators.network_id().unwrap(), id);
        let mut chain = sample();
        chain.chain_id = 1338;
        assert_ne!(chain.network_id().unwrap(), id);
        let mut reordered = sample();
        reordered.validators.reverse();
        assert_eq!(
            reordered.network_id().unwrap(),
            id,
            "file order is irrelevant"
        );
    }

    #[test]
    fn test_genesis_detects_validator_set_mismatch_in_store() {
        let genesis = sample();
        let store = MemKVStore::new();
        init_genesis_with_chain_id(
            store.clone(),
            genesis.chain_id,
            &genesis.validator_powers().unwrap(),
            &genesis.initial_accounts(),
        );
        assert!(genesis.verify_store_validator_set(&store).is_ok());

        let mut other = genesis.clone();
        other.validators[0].power = 7;
        assert!(other.verify_store_validator_set(&store).is_err());
    }

    #[test]
    fn test_protocol_section_is_validated_and_part_of_the_genesis_hash() {
        let mut genesis = sample();
        let without = genesis.state_commitment();
        // A genesis file without a `protocol` section still loads (no authorities).
        let mut json: serde_json::Value = serde_json::to_value(&genesis).unwrap();
        json.as_object_mut().unwrap().remove("protocol");
        let parsed: GenesisConfig = serde_json::from_value(json).unwrap();
        assert_eq!(parsed.protocol, ProtocolParams::default());

        genesis.protocol.coordinators = vec![authority(7)];
        assert!(genesis.validate().is_ok());
        assert_ne!(genesis.state_commitment(), without, "params are committed");
        // A validator key cannot double as a protocol authority: not as such (it is no hybrid
        // key) and not as the Ed25519 half of one.
        genesis.protocol.governance = vec![pubkey(1)];
        assert!(genesis.validate().is_err());
        genesis.protocol.governance = vec![authority(1)];
        let error = genesis.validate().unwrap_err();
        assert!(
            error.contains("cannot also be a protocol authority"),
            "{error}"
        );
        genesis.protocol.governance = vec![authority(8)];
        assert!(genesis.validate().is_ok());
    }

    /// TODO 8.5.2 F2: the pacemaker epoch length is a genesis parameter, so validators of one
    /// chain share it and a different value is a different genesis commitment.
    #[test]
    fn test_consensus_epoch_length_is_part_of_the_genesis_hash() {
        let mut genesis = sample();
        assert_eq!(
            genesis.protocol.consensus_epoch_length,
            crate::node::DEFAULT_EPOCH_LENGTH
        );
        let default_hash = genesis.state_commitment();
        genesis.protocol.consensus_epoch_length = 10;
        assert!(genesis.validate().is_ok());
        assert_ne!(genesis.state_commitment(), default_hash);
        genesis.protocol.consensus_epoch_length = 0;
        assert!(genesis.validate().is_err());
        genesis.protocol.consensus_epoch_length =
            crate::core::types::MAX_CONSENSUS_EPOCH_LENGTH + 1;
        assert!(genesis.validate().is_err());

        // A genesis file written before the field existed loads with the default.
        let mut json: serde_json::Value = serde_json::to_value(sample()).unwrap();
        json["protocol"]
            .as_object_mut()
            .unwrap()
            .remove("consensus_epoch_length");
        let parsed: GenesisConfig = serde_json::from_value(json).unwrap();
        assert_eq!(
            parsed.protocol.consensus_epoch_length,
            crate::node::DEFAULT_EPOCH_LENGTH
        );
    }
}
