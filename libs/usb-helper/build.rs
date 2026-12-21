fn main() {
    println!("cargo:rustc-link-arg=/ENTRY:start");
    println!("cargo:rustc-link-arg=/NODEFAULTLIB");
    println!("cargo:rustc-link-arg=/SUBSYSTEM:WINDOWS");
    println!("cargo:rustc-link-arg=/EMITPOGOPHASEINFO");
    println!("cargo:rustc-link-arg=/DEBUG:NONE");
}
