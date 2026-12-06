//! MIRASET PATCH #26 (vault ADR-0020): checking blocks whose parent certificate's signatures were
//! pruned.
//!
//! A pruned block cannot prove itself: its `justify` holds only a root. It is authentic if a
//! quorum certified it, which a sync response shows with a chain of hashes. Each block (or proof
//! header) names its parent's hash in `justify.block` and commits to its own fields through its
//! hash, so walking from a certificate that kept its signatures back down the chain authenticates
//! every block on the way.

use std::collections::HashSet;

use crate::{
    block_tree::{
        accessors::internal::{BlockTreeError, BlockTreeSingleton},
        pluggables::KVStore,
    },
    hotstuff::types::PhaseCertificate,
    types::{
        block::{Block, BlockHeader, CERTIFICATE_CHECKPOINT_INTERVAL},
        data_types::{BlockHeight, CryptoHash},
        signed_messages::Certificate,
    },
};

/// Most certificates one response makes the client verify, beyond one per
/// [`CERTIFICATE_CHECKPOINT_INTERVAL`] response blocks. An honest response needs one per run of
/// pruned blocks it ends or crosses: the certificate above the run, at a checkpoint or at the
/// end of the proof, so at most `blocks / 256 + 2`. A forged response could otherwise alternate
/// pruned and full links and force a verification per pair.
pub(crate) const MAX_PROOF_VERIFICATIONS: usize = 4;

/// The verification budget for a response of `blocks` blocks (review of patch #26: a fixed cap
/// would leave the lowest blocks of an honest, long response unproven).
pub(crate) fn verification_budget(blocks: usize) -> usize {
    blocks / CERTIFICATE_CHECKPOINT_INTERVAL as usize + MAX_PROOF_VERIFICATIONS
}

/// One link of the chain: a response block or a proof header.
struct Link<'a> {
    height: BlockHeight,
    hash: CryptoHash,
    justify: &'a PhaseCertificate,
    data_hash: CryptoHash,
}

impl Link<'_> {
    fn has_correct_hash(&self) -> bool {
        self.hash == Block::hash(self.height, self.justify, &self.data_hash)
    }
}

/// The hashes of blocks that `blocks` and `proof` show a quorum certified, as far as blocks with
/// pruned parent certificates need it. A block whose `justify` is pruned is authentic only if
/// its hash is in this set.
///
/// Walks from the top (last proof header, else last block) down. A link whose hash is correct
/// and certified certifies its parent. A link with a full `justify` above a pruned link
/// certifies its parent if that certificate verifies (one certificate per run of pruned links).
/// A link with a wrong hash certifies nothing, so every block below it stays unproven.
///
/// Returns an empty set when nothing is pruned (the common case: no work), or when the proof is
/// longer than [`CERTIFICATE_CHECKPOINT_INTERVAL`]. Verifies at most
/// [`verification_budget`] certificates; blocks below that stay unproven.
///
/// The set holds hashes, not blocks: check a block with [`pruned_block_is_certified`], which
/// recomputes its hash.
///
/// Certificates are verified against the client's validator sets, as every certificate block
/// sync checks; a proof crossing a validator set change fails to verify. Miraset does not change
/// its validator set (vault ADR-0016).
pub(crate) fn certified_blocks<K: KVStore>(
    blocks: &[Block],
    proof: &[BlockHeader],
    block_tree: &BlockTreeSingleton<K>,
) -> Result<HashSet<CryptoHash>, BlockTreeError> {
    let mut certified = HashSet::new();
    if proof.len() as u64 > CERTIFICATE_CHECKPOINT_INTERVAL
        || !blocks
            .iter()
            .any(|block| block.justify.signatures.is_pruned())
    {
        return Ok(certified);
    }
    let links: Vec<Link> = blocks
        .iter()
        .map(|block| Link {
            height: block.height,
            hash: block.hash,
            justify: &block.justify,
            data_hash: block.data_hash,
        })
        .chain(proof.iter().map(|header| Link {
            height: header.height,
            hash: header.hash,
            justify: &header.justify,
            data_hash: header.data_hash,
        }))
        .collect();

    let budget = verification_budget(blocks.len());
    let mut verifications = 0;
    for (index, link) in links.iter().enumerate().rev() {
        if !link.has_correct_hash() {
            continue;
        }
        if link.justify.signatures.is_pruned() {
            if certified.contains(&link.hash) {
                certified.insert(link.justify.block);
            }
            continue;
        }
        // The link below must be the pruned parent, with a hash of its own fields: a forged
        // link claiming a certified hash must not borrow this certificate.
        let below_is_pruned_parent = index
            .checked_sub(1)
            .and_then(|below| links.get(below))
            .is_some_and(|below| {
                below.hash == link.justify.block
                    && below.justify.signatures.is_pruned()
                    && below.has_correct_hash()
            });
        if !below_is_pruned_parent {
            continue;
        }
        if verifications == budget {
            break;
        }
        verifications += 1;
        if link.justify.is_correct(block_tree)? {
            certified.insert(link.justify.block);
        }
    }
    Ok(certified)
}

/// Whether a response block whose parent certificate was pruned is authentic: its hash is that
/// of its own fields and [`certified_blocks`] certified it. The hash is recomputed here because
/// the certified set holds hashes that blocks only claim.
pub(crate) fn pruned_block_is_certified(block: &Block, certified: &HashSet<CryptoHash>) -> bool {
    block.has_correct_hash() && certified.contains(&block.hash)
}

#[cfg(test)]
#[path = "certificate_proof_tests.rs"]
mod certificate_proof_tests;
