// The window image is set at runtime. Explorer needs the icon in each file.
use std::{env, path::PathBuf};

fn main() {
    let target = env::var("TARGET").unwrap();
    if !target.ends_with("-windows-msvc") {
        return;
    }

    let icons = PathBuf::from("../../packaging/icons");
    for name in ["CalendarSync.ico", "CalendarSync.rc"] {
        println!("cargo::rerun-if-changed={}", icons.join(name).display());
    }
    let resource = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("CalendarSync.res");
    let status = find_msvc_tools::find(&target, "rc.exe")
        .expect("Windows SDK resource compiler required for the application icon")
        .current_dir(icons)
        .arg("/fo")
        .arg(&resource)
        .arg("CalendarSync.rc")
        .status()
        .expect("Could not run the Windows SDK resource compiler");
    assert!(status.success(), "Could not compile CalendarSync.ico");
    println!("cargo::rustc-link-arg-bins={}", resource.display());
}
