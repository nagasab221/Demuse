//! Compiles the way to libtorrent, which scripts/torrent-engine.sh has built
//! (or scripts/windows-deps.sh for Windows), and gives the Windows program its
//! icon.

use std::path::{Path, PathBuf};

const VERSION: &str = "2.1.3";

fn main() {
    println!("cargo:rerun-if-changed=native/torrent.cpp");
    println!("cargo:rerun-if-env-changed=DEMUSE_NATIVE");
    println!("cargo:rerun-if-env-changed=DEMUSE_STATIC_SSL");
    let windows = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|o| o == "windows");
    let cache = || std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache")).join("demuse-build");
    let base = std::env::var_os("DEMUSE_NATIVE").map(PathBuf::from).unwrap_or_else(cache).join(if windows { "windows" } else { "" });
    let lt = base.join(format!("libtorrent-{VERSION}-split"));
    println!("cargo:rerun-if-changed={}", lt.join("done").display());
    let Ok(boost) = std::fs::read_to_string(lt.join("boost")) else {
        eprintln!("\nThe engine for torrents isn't built yet. Do that once, it takes a few minutes:\n\n    ./scripts/{}.sh\n", if windows { "windows-deps" } else { "torrent-engine" });
        std::process::exit(1);
    };
    let mut c = cc::Build::new();
    // The same choices as in the library; some change the layout of its types.
    for d in ["BOOST_ASIO_NO_DEPRECATED", "BOOST_SYSTEM_USE_UTF8", "TORRENT_USE_OPENSSL", "TORRENT_USE_LIBCRYPTO", "TORRENT_SSL_PEERS", "OPENSSL_NO_SSL2"] {
        c.define(d, None);
    }
    c.define("TORRENT_ABI_VERSION", "2");
    c.cpp(true).std("c++17").file("native/torrent.cpp").opt_level(2).warnings(false).flag_if_supported("-Wno-deprecated-declarations");
    let mut include = vec![lt.join("include"), PathBuf::from(boost.trim())];
    if windows {
        for (k, v) in [("_WIN32_WINNT", Some("0x0A00")), ("WIN32_LEAN_AND_MEAN", None), ("NOMINMAX", None), ("__USE_W32_SOCKETS", None), ("BOOST_ASIO_HAS_STD_CHRONO", None), ("_FILE_OFFSET_BITS", Some("64"))] {
            c.define(k, v);
        }
        include.push(openssl(&lt).join("include"));
        c.cpp_link_stdlib(None);
    }
    for i in include {
        c.flag("-isystem").flag(i.to_str().expect("a plain path"));
    }
    c.compile("demuse_torrent");
    println!("cargo:rustc-link-search=native={}", lt.join("lib").display());
    for l in ["torrent-rasterbar", "datachannel-static", "juice-static", "usrsctp"] {
        println!("cargo:rustc-link-lib=static={l}");
    }
    if windows {
        println!("cargo:rustc-link-search=native={}", openssl(&lt).join("lib").display());
        println!("cargo:rustc-link-search=native={}", base.join("llvm/x86_64-w64-mingw32/lib").display());
        for l in ["ssl", "crypto", "c++"] {
            println!("cargo:rustc-link-lib=static={l}");
        }
        for l in ["ws2_32", "mswsock", "iphlpapi", "crypt32", "bcrypt", "advapi32", "user32", "gdi32", "dbghelp"] {
            println!("cargo:rustc-link-lib=dylib={l}");
        }
        about(&base);
    } else {
        // For other computers it's built in: which one they have differs.
        let ours = std::env::var("DEMUSE_STATIC_SSL").ok();
        if let Some(dir) = &ours {
            println!("cargo:rustc-link-search=native={dir}");
            println!("cargo:rustc-env=DEMUSE_STATIC_SSL=1");
        }
        for l in ["ssl", "crypto"] {
            println!("cargo:rustc-link-lib={}={l}", if ours.is_some() { "static" } else { "dylib" });
        }
    }
}

fn openssl(lt: &Path) -> PathBuf {
    std::fs::read_to_string(lt.join("openssl")).expect("windows-deps.sh notes where it is").trim().into()
}

/// What Windows shows about the program: its icon, name and version, and that
/// it knows about sharp screens and long paths.
fn about(base: &Path) {
    println!("cargo:rerun-if-changed=assets/demuse.ico");
    println!("cargo:rerun-if-changed=assets/demuse.manifest");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("set by cargo"));
    let here = std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo");
    let v = std::env::var("CARGO_PKG_VERSION").expect("set by cargo");
    let text = format!(
        r#"1 ICON "{here}/assets/demuse.ico"
1 24 "{here}/assets/demuse.manifest"
1 VERSIONINFO
FILEVERSION {n},0
PRODUCTVERSION {n},0
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "FileDescription", "Demuse"
      VALUE "ProductName", "Demuse"
      VALUE "InternalName", "demuse"
      VALUE "OriginalFilename", "demuse.exe"
      VALUE "FileVersion", "{v}"
      VALUE "ProductVersion", "{v}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        n = v.replace('.', ",")
    );
    let (rc, res) = (out.join("demuse.rc"), out.join("demuse-rc.o"));
    std::fs::write(&rc, text).expect("can write to the build folder");
    let ok = std::process::Command::new(base.join("llvm/bin/x86_64-w64-mingw32-windres")).arg(&rc).arg("-o").arg(&res).status();
    assert!(ok.is_ok_and(|s| s.success()), "the icon couldn't be built in");
    println!("cargo:rustc-link-arg-bins={}", res.display());
}
