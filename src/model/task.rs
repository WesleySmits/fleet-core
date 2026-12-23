//! What other programs are doing in the checkouts of this computer.

use serde::{Deserialize, Serialize};

use super::{CheckoutId, Millis};

/// Tasks of T3 Code, counted for each checkout. Never what they are about.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tasks {
    /// Only checkouts of this document that have any, by ID.
    pub checkouts: Vec<CheckoutTasks>,
    /// How many tasks belong to no checkout in this document.
    pub elsewhere: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckoutTasks {
    pub checkout: CheckoutId,
    /// Those that nobody archived. One that another task started is not counted.
    pub tasks: u32,
    /// How many are at work. Here and below, those that a task started count too.
    pub running: u32,
    /// How many ask a person something, and go on after the answer.
    pub waiting: u32,
    /// When something last happened in one of them.
    pub last_active_ms: Millis,
}

impl CheckoutTasks {
    pub fn add(&mut self, other: &Self) {
        self.tasks = self.tasks.saturating_add(other.tasks);
        self.running = self.running.saturating_add(other.running);
        self.waiting = self.waiting.saturating_add(other.waiting);
        self.last_active_ms = self.last_active_ms.max(other.last_active_ms);
    }
}
