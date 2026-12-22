//! A single validator's network that a test can pause, to submit several transactions before
//! consensus sees any of them.
#![allow(dead_code)]

use hotstuff_rs::networking::messages::{Message, ProgressMessage};
use hotstuff_rs::networking::network::Network;
use hotstuff_rs::pacemaker::messages::PacemakerMessage;
use hotstuff_rs::types::crypto_primitives::VerifyingKey;
use hotstuff_rs::types::data_types::ViewNumber;
use hotstuff_rs::types::update_sets::ValidatorSetUpdates;
use hotstuff_rs::types::validator_set::ValidatorSet;
use miraset_chain::network::ChannelNetwork;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(5);
const IDLE_DEADLINE: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Gate {
    is_paused: bool,
    /// Last view that timed out while paused, and how many times in a row.
    timeouts: Option<(ViewNumber, u32)>,
}

/// `ChannelNetwork`, except that nothing is received while paused. Messages stay queued.
#[derive(Clone)]
pub struct PausableNetwork {
    inner: ChannelNetwork,
    gate: Arc<Mutex<Gate>>,
}

impl PausableNetwork {
    pub fn new(inner: ChannelNetwork) -> Self {
        Self {
            inner,
            gate: Arc::default(),
        }
    }

    /// Stop delivery and wait until the validator can do nothing: no commit and no block
    /// production until [`Self::resume`].
    ///
    /// A view ends only through received messages. The first timeout may still leave messages
    /// delivered before the pause; between two timeouts of one view the replica has drained
    /// them without leaving the view, so it is idle.
    pub fn pause_until_idle(&self) {
        *self.gate.lock().unwrap() = Gate {
            is_paused: true,
            timeouts: None,
        };
        let deadline = Instant::now() + IDLE_DEADLINE;
        while self
            .gate
            .lock()
            .unwrap()
            .timeouts
            .is_none_or(|(_, count)| count < 2)
        {
            assert!(Instant::now() < deadline, "the validator never went idle");
            std::thread::sleep(POLL);
        }
    }

    pub fn resume(&self) {
        *self.gate.lock().unwrap() = Gate::default();
    }
}

impl Network for PausableNetwork {
    fn init_validator_set(&mut self, validator_set: ValidatorSet) {
        self.inner.init_validator_set(validator_set);
    }

    fn update_validator_set(&mut self, updates: ValidatorSetUpdates) {
        self.inner.update_validator_set(updates);
    }

    fn broadcast(&mut self, message: Message) {
        if let Message::ProgressMessage(ProgressMessage::PacemakerMessage(
            PacemakerMessage::TimeoutVote(vote),
        )) = &message
        {
            let mut gate = self.gate.lock().unwrap();
            if gate.is_paused {
                let repeated = match gate.timeouts {
                    Some((view, count)) if view == vote.view => count + 1,
                    _ => 1,
                };
                gate.timeouts = Some((vote.view, repeated));
            }
        }
        self.inner.broadcast(message);
    }

    fn send(&mut self, peer: VerifyingKey, message: Message) {
        self.inner.send(peer, message);
    }

    fn recv(&mut self) -> Option<(VerifyingKey, Message)> {
        if self.gate.lock().unwrap().is_paused {
            std::thread::sleep(POLL);
            return None;
        }
        self.inner.recv()
    }
}
