fn main() {
    // Look for bundled compatibility libraries next to the binary (release
    // tarball: <dir>/lib) and in the user install location
    // (<prefix>/bin/ricochet -> <prefix>/lib/ricochet). System libraries remain
    // the fallback when no bundled copy is present.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!(
            "cargo:rustc-link-arg-bins=-Wl,--disable-new-dtags,-rpath,$ORIGIN/lib:$ORIGIN/../lib/ricochet"
        );
    }
}
