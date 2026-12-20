fn main() {
    println!("cargo:rerun-if-changed=src/guest_contacts.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let mut build = cc::Build::new();
        if std::env::var_os("CARGO_FEATURE_MAC_APP_STORE").is_some() {
            println!("cargo:rerun-if-changed=src/store_service.m");
            println!("cargo:rustc-link-lib=framework=ServiceManagement");
            build.define("SCS_STORE", None).file("src/store_service.m");
        } else {
            println!("cargo:rustc-link-lib=framework=Contacts");
        }
        build
            .file("src/guest_contacts.m")
            .flag("-fobjc-arc")
            .flag("-fblocks")
            .compile("calendar_guest_contacts");
        println!("cargo:rustc-link-lib=framework=Foundation");
        println!("cargo:rustc-link-lib=framework=Security");
        println!("cargo:rustc-link-lib=framework=LocalAuthentication");
    }
}
