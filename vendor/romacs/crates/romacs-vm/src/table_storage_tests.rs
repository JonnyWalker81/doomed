//! A table's storage (`table/storage.rs`): one element at a time, and two
//! different elements at once.
use super::storage::Storage;

#[test]
fn a_pair_is_two_different_elements() {
    let mut s = Storage::from(vec![10u64, 20, 30, 40]);
    let (target, source) = s.pair_mut(3, 1);
    *target += *source;
    let (target, source) = s.pair_mut(0, 2);
    *target += *source;
    assert_eq!(s.as_slice(), &[40, 20, 30, 60]);
    assert!(std::panic::catch_unwind(move || { let mut s = s; s.pair_mut(1, 1).0.clone_from(&0); }).is_err(), "one element twice");
}

#[test]
fn an_element_is_read_and_written_by_its_index() {
    let mut s = Storage::from(vec![1u8, 2, 3]);
    s[1] = 7;
    *s.at_mut(2) += 1;
    assert_eq!((s[0], s[1], s[2], s.get(3)), (1, 7, 4, None));
    s.push(5);
    assert_eq!(s.len(), 4);
}
