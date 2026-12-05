//! Multi-Paxos using the CS5414 notes' terminology.
//! PaxosServer owns shared protocol state; phase1/phase2/heartbeat implement it.
//! `cluster` hosts several servers in one process for the `--PAXOS` runtime.
//! LocalProposer is a test double. The playable --NONE runtime does not use it.
pub mod acceptor;
pub mod batcher;
pub mod cluster;
mod heartbeat;
pub mod paxos;
pub mod phase1;
pub mod phase2;
pub mod proposer;
pub mod replica;
pub mod session;
pub mod types;

#[cfg(test)]
mod tests;
