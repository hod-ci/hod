use super::*;

#[test]
fn absolute_goes_up_after_a_missing_directory() {
    let base = std::env::temp_dir().join(format!("kiln-absolute-{}", std::process::id()));
    std::fs::create_dir_all(base.join("p")).unwrap();
    let real = base.canonicalize().unwrap();
    // x doesn't exist: the `..` still undoes it.
    assert_eq!(
        absolute(&base.join("x/../p/out")).unwrap(),
        real.join("p/out")
    );
    assert_eq!(
        absolute(&base.join("x/y/../../out")).unwrap(),
        real.join("out")
    );
    assert_eq!(absolute(&base.join("p/./new")).unwrap(), real.join("p/new"));
    assert_eq!(
        absolute(&base.join("p/../../q")).unwrap(),
        real.parent().unwrap().join("q")
    );
    std::fs::remove_dir_all(&base).unwrap();
}
