//! bottle runs the VM side's code (vm/) by running bottle-vm, never by linking it: bottle depends
//! on none of vm/'s crates but bottle-formats, the types of the JSON bottle-vm takes and gives.
//! Libraries both use (serde, sha2) are fine.

#[test]
fn bottle_depends_on_none_of_the_vms_crates_but_its_formats() {
    let manifest =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")).unwrap();
    let mut section = "";
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line;
            continue;
        }
        if section.contains("dependencies") {
            let name = line.split(['=', '.', ' ']).next().unwrap_or_default();
            assert!(
                !name.starts_with("bottle-") || name == "bottle-formats",
                "bottle depends on {name}: run bottle-vm instead"
            );
        }
    }
}
