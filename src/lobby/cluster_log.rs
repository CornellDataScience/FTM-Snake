//! Server-terminal view of a --PAXOS round: the computers that started, every
//! role change (elections, failovers, destroyed computers), and a status table
//! every few seconds. It reads the same `ClusterState` the browsers receive.
use crate::protocol::{ClusterState, NodeRole};

/// Simulated time between status tables.
const TABLE_EVERY_MS: u64 = 2_000;

#[derive(Default)]
pub(super) struct ClusterLog {
    roles: Vec<NodeRole>,
    next_table_ms: u64,
}

impl ClusterLog {
    pub fn observe(&mut self, cluster: &ClusterState) {
        let time = cluster.time_ms as f64 / 1000.0;
        if self.roles.is_empty() {
            let ids: Vec<_> = cluster.nodes.iter().map(|n| n.id.to_string()).collect();
            println!(
                "[paxos {time:6.2}s] cluster up: {} computers ({}), majority {}",
                ids.len(),
                ids.join(", "),
                cluster.majority
            );
            self.roles = vec![NodeRole::Follower; cluster.nodes.len()];
        }
        for (node, old) in cluster.nodes.iter().zip(&mut self.roles) {
            if node.role == *old {
                continue;
            }
            let ballot = node
                .ballot
                .map(|b| format!(" (ballot {}.{})", b.counter, b.node_id))
                .unwrap_or_default();
            println!(
                "[paxos {time:6.2}s] computer {}: {} -> {}{ballot}",
                node.id,
                role_name(*old),
                role_name(node.role)
            );
            *old = node.role;
        }
        if !cluster.has_quorum && cluster.time_ms >= self.next_table_ms {
            println!("[paxos {time:6.2}s] NO MAJORITY: nothing can be decided");
        }
        if cluster.time_ms >= self.next_table_ms {
            self.next_table_ms = cluster.time_ms + TABLE_EVERY_MS;
            self.table(cluster);
        }
    }

    fn table(&self, cluster: &ClusterState) {
        println!(
            "[paxos {:6.2}s] computer  role        ballot  executed  tick  sent  received",
            cluster.time_ms as f64 / 1000.0
        );
        for node in &cluster.nodes {
            let ballot = node
                .ballot
                .map(|b| format!("{}.{}", b.counter, b.node_id))
                .unwrap_or_else(|| "-".into());
            let executed = node
                .executed_through
                .map(|slot| slot.to_string())
                .unwrap_or_else(|| "-".into());
            println!(
                "                 {:<8}  {:<10}  {:<6}  {:<8}  {:<4}  {:<4}  {}",
                node.id,
                role_name(node.role),
                ballot,
                executed,
                node.next_tick,
                node.sent,
                node.received
            );
        }
    }
}

fn role_name(role: NodeRole) -> &'static str {
    match role {
        NodeRole::Leader => "leader",
        NodeRole::Recovering => "recovering",
        NodeRole::Candidate => "candidate",
        NodeRole::Follower => "follower",
        NodeRole::Crashed => "DESTROYED",
    }
}
