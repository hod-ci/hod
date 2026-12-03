use super::conn::Sniff;

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

#[test]
fn the_sniff_ends_on_the_first_byte_off_the_preface() {
    assert_eq!(Sniff::Matching(0).feed(b"GET / HTTP/1.1\r\n"), Sniff::Done);
    assert_eq!(Sniff::Matching(0).feed(b"PRX"), Sniff::Done);
    assert_eq!(Sniff::Matching(0).feed(b""), Sniff::Matching(0));
}

#[test]
fn the_sniff_waits_through_a_prefix_of_the_preface() {
    assert_eq!(Sniff::Matching(0).feed(b"PRI * HTTP"), Sniff::Matching(10));
    let mut sniff = Sniff::Matching(0);
    for (i, b) in PREFACE.iter().enumerate() {
        sniff = sniff.feed(&[*b]);
        if i + 1 < PREFACE.len() {
            assert_eq!(sniff, Sniff::Matching(i + 1), "byte {i}");
        }
    }
    assert_eq!(sniff, Sniff::Done, "the whole preface");
}

#[test]
fn the_sniff_ends_with_the_whole_preface_whatever_follows() {
    let mut bytes = PREFACE.to_vec();
    bytes.extend_from_slice(b"\0\0\x12\x04");
    assert_eq!(Sniff::Matching(0).feed(&bytes), Sniff::Done);
    assert_eq!(Sniff::Done.feed(b"PRI"), Sniff::Done);
}

#[test]
fn the_cap_fits_under_the_open_file_limit() {
    // Whatever the machine's limit, the cap never grows and stays at
    // least 1.
    let fit = super::raise_nofile(usize::MAX);
    assert!((1..usize::MAX).contains(&fit));
    assert_eq!(super::raise_nofile(1), 1);
}
