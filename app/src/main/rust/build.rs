use std::env;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=.cargo/config.toml");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    if target_os == "android" {
        // Guarantee 16 KB ELF segment alignment required by Android 15/16/17 devices.
        println!("cargo:rustc-link-arg=-Wl,-z,max-page-size=16384");
        println!("cargo:rustc-link-arg=-Wl,-z,common-page-size=16384");

        // Guard against missing LIBSQLITE3_FLAGS when invoked outside `.cargo/config.toml`.
        if env::var_os("LIBSQLITE3_FLAGS").is_none() {
            println!("cargo:warning=LIBSQLITE3_FLAGS not set; configure .cargo/config.toml for SQLITE_ENABLE_RTREE");
        }

        // Propagate ABI-specific page-size and section-GC hints to downstream build scripts.
        let arch_key = match target_arch.as_str() {
            "aarch64" => Some("aarch64_linux_android"),
            "x86_64" => Some("x86_64_linux_android"),
            _ => None,
        };
        if let Some(key) = arch_key {
            let cflags_var = format!("CFLAGS_{key}");
            let ldflags_var = format!("LDFLAGS_{key}");
            let required_align = "-Wl,-z,max-page-size=16384 -Wl,-z,common-page-size=16384";
            if env::var(&cflags_var).is_err() {
                println!(
                    "cargo:warning={cflags_var} not set; ensure C/SQLite objects receive {required_align}"
                );
            }
            if env::var(&ldflags_var).is_err() {
                println!(
                    "cargo:warning={ldflags_var} not set; ensure C/SQLite links receive {required_align}"
                );
            }
        }
    }
}
