fn main() {
    println!("cargo:rerun-if-env-changed=ORBIT_READER_SHA256");
    if let Some(hash) = std::env::var_os("ORBIT_READER_SHA256") {
        assert!(
            hash.to_str()
                .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())),
            "ORBIT_READER_SHA256 must be exactly 64 hexadecimal digits"
        );
    }
    tauri_build::build()
}
