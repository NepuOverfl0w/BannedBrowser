//! Each client (a profile, or a private window) names its own storage partition; clones of
//! a client share it.
use bb_net::{Client, ClientConfig};

#[test]
fn clients_have_distinct_partitions_and_clones_share_theirs() {
    let a = Client::new(ClientConfig::default());
    let b = Client::new(ClientConfig::default());
    assert_ne!(a.partition(), b.partition());
    assert_eq!(a.partition(), a.clone().partition());
}
