//! Compiles the way to libtorrent, which scripts/torrent-engine.sh has built.

use std::path::PathBuf;

const VERSION: &str = "2.1.3";

fn main() {
    println!("cargo:rerun-if-changed=native/torrent.cpp");
    println!("cargo:rerun-if-env-changed=DEMUSE_NATIVE");
    let cache = || std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache")).join("demuse-build");
    let base = std::env::var_os("DEMUSE_NATIVE").map(PathBuf::from).unwrap_or_else(cache);
    let lt = base.join(format!("libtorrent-{VERSION}-split"));
    println!("cargo:rerun-if-changed={}", lt.join("done").display());
    let Ok(boost) = std::fs::read_to_string(lt.join("boost")) else {
        eprintln!("\nThe engine for torrents isn't built yet. Do that once, it takes a few minutes:\n\n    ./scripts/torrent-engine.sh\n");
        std::process::exit(1);
    };
    let mut c = cc::Build::new();
    // The same choices as in the library; some change the layout of its types.
    for d in ["BOOST_ASIO_NO_DEPRECATED", "BOOST_SYSTEM_USE_UTF8", "TORRENT_USE_OPENSSL", "TORRENT_USE_LIBCRYPTO", "TORRENT_SSL_PEERS", "OPENSSL_NO_SSL2"] {
        c.define(d, None);
    }
    c.define("TORRENT_ABI_VERSION", "2");
    c.cpp(true).std("c++17").file("native/torrent.cpp").opt_level(2).warnings(false).flag_if_supported("-Wno-deprecated-declarations");
    for i in [lt.join("include"), PathBuf::from(boost.trim())] {
        c.flag("-isystem").flag(i.to_str().expect("a plain path"));
    }
    c.compile("demuse_torrent");
    println!("cargo:rustc-link-search=native={}", lt.join("lib").display());
    for l in ["torrent-rasterbar", "datachannel-static", "juice-static", "usrsctp"] {
        println!("cargo:rustc-link-lib=static={l}");
    }
    for l in ["ssl", "crypto"] {
        println!("cargo:rustc-link-lib=dylib={l}");
    }
}
