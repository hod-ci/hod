use super::jobs::topo_sort;
use super::names::{closest, edit_distance, first_line};
use super::*;

#[test]
fn edit_distance_counts_swaps_once() {
    assert_eq!(edit_distance("rnu", "run"), 1);
    assert_eq!(edit_distance("need", "needs"), 1);
    assert_eq!(closest("need", &["needs", "env"]), Some("needs".into()));
    assert_eq!(closest("xyz", &["needs"]), None);
}

#[test]
fn first_line_shortens() {
    assert_eq!(first_line("  go test ./...\nmore", 60), "go test ./... …");
    assert_eq!(first_line("ééééé", 3), "ééé…");
}

#[test]
fn topo_sort_orders_and_finds_cycles() {
    let names: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
    let deps = HashMap::from([("a".to_string(), vec!["c".to_string()])]);
    assert_eq!(topo_sort(&names, &deps).unwrap(), ["c", "a", "b"]);
    let deps = HashMap::from([
        ("a".to_string(), vec!["b".to_string()]),
        ("b".to_string(), vec!["a".to_string()]),
    ]);
    assert_eq!(topo_sort(&names, &deps).unwrap_err(), ["a", "b"]);
}
