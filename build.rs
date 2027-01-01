//! Gives the program file its icon. The resource is written directly, so building
//! needs nothing beyond the linker.
#[path = "src/logo.rs"]
mod logo;

fn resource(kind: u16, name: u16, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32u32.to_le_bytes());
    for id in [kind, name] {
        out.extend(0xffffu16.to_le_bytes());
        out.extend(id.to_le_bytes());
    }
    out.extend([0; 4]);
    out.extend(0x1010u16.to_le_bytes());
    out.extend([0; 10]);
    out.extend(data);
    out.resize(out.len().next_multiple_of(4), 0);
    out
}
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/logo.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    let color = [176, 140, 255];
    // Every resource file starts with an empty record.
    let mut out = vec![0, 0, 0, 0, 32, 0, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0];
    out.resize(32, 0);
    let mut group = logo::header();
    for (i, size) in logo::SIZES.into_iter().enumerate() {
        let id = i as u16 + 1;
        let data = logo::image(size, color);
        out.extend(resource(3, id, &data));
        group.extend(logo::entry(size, data.len()));
        group.extend(id.to_le_bytes());
    }
    out.extend(resource(14, 1, &group));
    let path = std::path::Path::new(&std::env::var_os("OUT_DIR").unwrap()).join("rewind.res");
    std::fs::write(&path, out).unwrap();
    println!("cargo:rustc-link-arg-bins={}", path.display());
}
