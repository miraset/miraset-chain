//! What a committed block contains, for `GET /v1/blocks/{height}` (TODO 8.5.3, owner decision
//! 2026-11-28): its time and the ids of the items it settled, so a client or the load
//! generator can confirm a whole block with one read instead of one read per item.

use crate::core::types::BlockPayload;
use serde::{Deserialize, Serialize};

/// Ids of a block's items, in block order: transactions as `"<sender>:<nonce>"` (the id
/// `POST /v1/transactions` returns), receipts by task id (the id `POST /v1/receipts` returns).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockContents {
    /// Proposer time (Unix ms) carried in the payload; 0 for a block without one.
    pub timestamp_ms: u64,
    pub transactions: Vec<String>,
    pub receipts: Vec<String>,
}

impl BlockContents {
    pub fn of(payload: &BlockPayload) -> Self {
        Self {
            timestamp_ms: payload.timestamp_ms,
            transactions: payload
                .transactions
                .iter()
                .map(|tx| format!("{}:{}", tx.sender, tx.nonce))
                .collect(),
            receipts: payload
                .compute_receipts
                .iter()
                .map(|receipt| receipt.task_id.clone())
                .collect(),
        }
    }

    /// Contents of a block's data: the first datum is the payload body (the second, its
    /// witness, is not needed here); a block without data has none. `None` if the payload does not decode.
    pub fn from_block_data(first_datum: Option<&[u8]>) -> Option<Self> {
        match first_datum {
            None => Some(Self::default()),
            Some(bytes) => BlockPayload::from_bytes(bytes).ok().map(|p| Self::of(&p)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::{ComputeReceipt, Transaction};

    #[test]
    fn test_contents_list_item_ids_in_block_order() {
        let tx = |sender: &str, nonce| Transaction::new(sender, nonce, "to", 1, 1);
        let receipt = |task| ComputeReceipt::new(task, "c", "w", "co", "m", "p", 1, 1, 1);
        let payload = BlockPayload {
            transactions: vec![tx("bob", 4), tx("alice", 0)],
            compute_receipts: vec![receipt("task-9"), receipt("task-2")],
            ..BlockPayload::default().with_timestamp_ms(1_700)
        };
        let contents = BlockContents::of(&payload);
        assert_eq!(contents.timestamp_ms, 1_700);
        assert_eq!(contents.transactions, ["bob:4", "alice:0"]);
        assert_eq!(contents.receipts, ["task-9", "task-2"]);
    }

    #[test]
    fn test_a_block_without_data_is_empty_and_garbage_is_none() {
        assert_eq!(
            BlockContents::from_block_data(None),
            Some(BlockContents::default())
        );
        assert_eq!(BlockContents::from_block_data(Some(b"not a payload")), None);
        let bytes = BlockPayload::default().with_timestamp_ms(5).to_bytes();
        assert_eq!(
            BlockContents::from_block_data(Some(&bytes)).map(|c| c.timestamp_ms),
            Some(5)
        );
    }
}
