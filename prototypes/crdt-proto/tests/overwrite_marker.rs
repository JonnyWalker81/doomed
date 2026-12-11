use crdt_proto::{Origin, Site};
use romacs_store_pub::Bias;
#[test]
fn overwrite_keeps_marker() {
    let mut s = Site::new("abcü\rdef".as_bytes());
    s.place_marker(0, 6, Bias::Right);
    s.place_marker(1, 6, Bias::Left);
    s.place_marker(2, 5, Bias::Right);
    s.overwrite(3..6, "ü\r".as_bytes(), Origin::Remote).unwrap();
    eprintln!("{:?} {:?} {:?}", s.marker(0), s.marker(1), s.marker(2));
}
