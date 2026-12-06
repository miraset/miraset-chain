//! MIRASET PATCH #26 (vault ADR-0020): dropping the signatures of committed blocks' parent
//! certificates. The block hash commits to them through a root, which the block keeps.
//!
//! The library never prunes on its own: the application decides when (a retention window) and
//! calls [`prune_certificate_signatures`] for committed blocks, in its own write batches.

use borsh::BorshSerialize;

use crate::types::{block::keeps_certificate, data_types::CryptoHash};

use super::{
    pluggables::{KVGet, KVGetError, WriteBatch},
    variables::{concat, BLOCKS, BLOCK_JUSTIFY},
};

/// Write `block`'s parent certificate with its signatures replaced by their root into `batch`.
/// Returns whether it did: only a committed block that is not a checkpoint
/// ([`keeps_certificate`]), not justified by the genesis PC and not pruned already is pruned.
pub fn prune_certificate_signatures<K: KVGet, W: WriteBatch>(
    store: &K,
    batch: &mut W,
    block: &CryptoHash,
) -> Result<bool, KVGetError> {
    let Some(height) = store.block_height(block)? else {
        return Ok(false);
    };
    let committed = store.block_at_height(height)?.as_ref() == Some(block);
    let mut justify = store.block_justify(block)?;
    if !committed
        || keeps_certificate(height)
        || justify.is_genesis_pc()
        || justify.signatures.is_pruned()
    {
        return Ok(false);
    }
    justify.signatures = justify.signatures.pruned();
    batch.set(
        &concat(&concat(&BLOCKS, &block.bytes()), &BLOCK_JUSTIFY),
        &justify
            .try_to_vec()
            .expect("borsh encoding of a certificate cannot fail"),
    );
    Ok(true)
}
