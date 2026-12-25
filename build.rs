fn main() {
    // Dans l'AppImage, le programme et ses bibliothèques se trouvent l'un par rapport à l'autre.
    // Le chemin « ancien style » vaut aussi pour les bibliothèques que ces bibliothèques demandent.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg-bins=-Wl,--disable-new-dtags,-rpath,$ORIGIN/../lib");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
