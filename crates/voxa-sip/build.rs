fn main() {
    println!("cargo:rerun-if-changed=csrc/voxa_pjsip.h");
    println!("cargo:rerun-if-changed=csrc/voxa_pjsip.c");

    let pj = pkg_config::Config::new()
        .atleast_version("2.18")
        .probe("libpjproject")
        .expect("libpjproject >= 2.18 not found; run inside `nix develop` or the Voxa Containerfile");

    let mut build = cc::Build::new();
    build.file("csrc/voxa_pjsip.c").include("csrc");

    for path in &pj.include_paths {
        build.include(path);
    }
    for (key, val) in &pj.defines {
        build.define(key, val.as_deref());
    }

    build.warnings(true).compile("voxa_pjsip");
}
