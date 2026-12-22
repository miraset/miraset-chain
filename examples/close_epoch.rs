//! Print a signed epoch close as JSON, ready to POST to `/v1/transactions`. For devnets and the
//! growth measurement (`scripts/devnet/growth/`); it reads the governance key from a file.
//!
//! `cargo run --example close_epoch -- <genesis.json> <governance.key> <epoch id> <nonce> <fee>`

use miraset_chain::{core::types::Transaction, devnet, node::GenesisConfig};
use std::{error::Error, path::Path};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [genesis, key, epoch, nonce, fee] = args.as_slice() else {
        return Err(
            "usage: close_epoch <genesis> <governance key> <epoch id> <nonce> <fee>".into(),
        );
    };
    let network = GenesisConfig::load(Path::new(genesis))?.network_id()?;
    let key = devnet::read_account_key_file(Path::new(key))?;
    let mut close =
        Transaction::new_epoch_advance(key.address(), nonce.parse()?, fee.parse()?, epoch.parse()?);
    close.sign_with(&key, network, true);
    println!("{}", serde_json::to_string(&close)?);
    Ok(())
}
