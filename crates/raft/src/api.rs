//! Port of `raft/api.go`: the `raft` RPC namespace (`PublicRaftAPI`), with Go's result shapes.

use crate::address::Address;
use crate::handler::{PmError, ProtocolManager, RaftNodeInfo};
use quorum_rpc::{Api, Service};
use serde::Serialize;
use std::sync::Arc;

/// `ClusterInfo`: an `Address` (its `raftId`, `nodeId`, `p2pPort`, `raftPort`, `hostname` JSON
/// fields, in Go's order) plus the role and whether the node is reachable.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ClusterInfo {
    pub raft_id: u16,
    pub node_id: String,
    pub p2p_port: u16,
    pub raft_port: u16,
    pub hostname: String,
    pub role: String,
    pub node_active: bool,
}

/// The JSON of `RaftNodeInfo` (also what `NodeInfo` consumers get).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RaftNodeInfoJson {
    pub cluster_size: usize,
    pub role: String,
    pub address: Option<AddressJson>,
    pub peer_addresses: Vec<AddressJson>,
    pub removed_peer_ids: Vec<u16>,
    pub applied_index: u64,
    pub snapshot_index: u64,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AddressJson {
    pub raft_id: u16,
    pub node_id: String,
    pub p2p_port: u16,
    pub raft_port: u16,
    pub hostname: String,
}

impl From<&Address> for AddressJson {
    fn from(a: &Address) -> AddressJson {
        AddressJson { raft_id: a.raft_id, node_id: a.node_id.iter().map(|b| format!("{:02x}", b)).collect(), p2p_port: a.p2p_port, raft_port: a.raft_port, hostname: a.hostname_str().into_owned() }
    }
}

impl From<RaftNodeInfo> for RaftNodeInfoJson {
    fn from(i: RaftNodeInfo) -> Self {
        RaftNodeInfoJson {
            cluster_size: i.cluster_size,
            role: i.role,
            address: i.address.as_ref().map(AddressJson::from),
            peer_addresses: i.peer_addresses.iter().map(AddressJson::from).collect(),
            removed_peer_ids: i.removed_peer_ids,
            applied_index: i.applied_index,
            snapshot_index: i.snapshot_index,
        }
    }
}

/// `PublicRaftAPI`
pub struct PublicRaftApi {
    pm: Arc<ProtocolManager>,
}

fn rpc_err(e: PmError) -> quorum_rpc::Error {
    quorum_rpc::Error::Other(e.to_string())
}

impl PublicRaftApi {
    pub fn new(pm: Arc<ProtocolManager>) -> Arc<PublicRaftApi> {
        Arc::new(PublicRaftApi { pm })
    }

    /// helper function to check if self node is part of cluster
    fn check_if_node_in_cluster(&self) -> Result<(), PmError> {
        if self.pm.is_id_removed_local() {
            return Err(PmError::Msg("node not part of raft cluster. operations not allowed".into()));
        }
        Ok(())
    }

    pub fn role(&self) -> String {
        if self.check_if_node_in_cluster().is_err() {
            return String::new();
        }
        if self.pm.leader_address().is_err() {
            return String::new();
        }
        self.pm.node_info().role
    }

    pub fn add_peer(&self, enode_id: &str) -> Result<u16, PmError> {
        self.check_if_node_in_cluster()?;
        self.pm.propose_new_peer(enode_id, false)
    }

    pub fn add_learner(&self, enode_id: &str) -> Result<u16, PmError> {
        self.check_if_node_in_cluster()?;
        self.pm.propose_new_peer(enode_id, true)
    }

    pub fn promote_to_peer(&self, raft_id: u16) -> Result<bool, PmError> {
        self.check_if_node_in_cluster()?;
        self.pm.promote_to_peer(raft_id)
    }

    pub fn remove_peer(&self, raft_id: u16) -> Result<(), PmError> {
        self.check_if_node_in_cluster()?;
        self.pm.propose_peer_removal(raft_id)
    }

    pub fn leader(&self) -> Result<String, PmError> {
        let addr = self.pm.leader_address()?;
        Ok(AddressJson::from(&addr).node_id)
    }

    pub fn cluster(&self) -> Vec<ClusterInfo> {
        // check if the node has already been removed from cluster; if yes return nothing
        if self.check_if_node_in_cluster().is_err() {
            return Vec::new();
        }
        let node_info = self.pm.node_info();
        if node_info.role.is_empty() {
            return Vec::new();
        }
        let leader = self.pm.leader_address();
        let no_leader = leader.is_err();
        if no_leader && self.pm.node_info().role.is_empty() {
            return Vec::new();
        }
        let mut addresses: Vec<Address> = node_info.peer_addresses.clone();
        if let Some(a) = node_info.address.clone() {
            addresses.push(a);
        }
        addresses
            .iter()
            .map(|a| {
                let mut role = "";
                if let Ok(l) = &leader {
                    if a.raft_id == l.raft_id {
                        role = "minter";
                    } else if self.pm.is_learner_id(a.raft_id) {
                        role = "learner";
                    } else if self.pm.is_verifier(a.raft_id) {
                        role = "verifier";
                    }
                }
                let j = AddressJson::from(a);
                ClusterInfo { raft_id: j.raft_id, node_id: j.node_id, p2p_port: j.p2p_port, raft_port: j.raft_port, hostname: j.hostname, role: role.to_string(), node_active: self.check_if_node_is_active(a.raft_id) }
            })
            .collect()
    }

    /// `checkIfNodeIsActive`: the raft node is active when `ActiveSince` is non-zero.
    fn check_if_node_is_active(&self, raft_id: u16) -> bool {
        if raft_id == self.pm.raft_id() {
            return true;
        }
        self.pm.transport().map_or(false, |t| t.active_since(raft_id as u64).is_some())
    }

    pub fn get_raft_id(&self, enode_id: &str) -> Result<u16, PmError> {
        self.pm.fetch_raft_id(enode_id)
    }

    /// The RPC service (`raft_*` methods).
    pub fn service(self: Arc<Self>) -> Service {
        let a: Vec<Arc<PublicRaftApi>> = (0..8).map(|_| self.clone()).collect();
        let mut a = a.into_iter();
        let (a0, a1, a2, a3, a4, a5, a6, a7) = (a.next().unwrap(), a.next().unwrap(), a.next().unwrap(), a.next().unwrap(), a.next().unwrap(), a.next().unwrap(), a.next().unwrap(), a.next().unwrap());
        Service::named("*raft.PublicRaftAPI")
            .method("role", move || Ok::<_, quorum_rpc::Error>(a0.role()))
            .method("addPeer", move |e: String| a1.add_peer(&e).map_err(rpc_err))
            .method("addLearner", move |e: String| a2.add_learner(&e).map_err(rpc_err))
            .method("promoteToPeer", move |id: u16| a3.promote_to_peer(id).map_err(rpc_err))
            .method("removePeer", move |id: u16| a4.remove_peer(id).map_err(rpc_err))
            .method("leader", move || a5.leader().map_err(rpc_err))
            .method("cluster", move || Ok::<_, quorum_rpc::Error>(a6.cluster()))
            .method("getRaftId", move |e: String| a7.get_raft_id(&e).map_err(rpc_err))
    }

    /// The `rpc.API` registration (`raft`, version 1.0, public).
    pub fn rpc_api(self: Arc<Self>) -> Api {
        Api { namespace: "raft".into(), version: "1.0".into(), service: self.service(), public: true }
    }
}
