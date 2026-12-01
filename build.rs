// build.rs
use std::process::Command;

fn main() {
    let output = Command::new("date")
        .args(["+%Y-%m-%d"]) // Adjust format as needed
        .output()
        .expect("Failed to execute date command");

    let build_date = String::from_utf8(output.stdout).unwrap();
    for (i, component) in build_date.split("-").enumerate() {
        println!("cargo:rustc-env=BUILD_DATE_{}={}", i, component.trim());
    }
}
