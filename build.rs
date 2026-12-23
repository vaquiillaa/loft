use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if Path::new("assets/icon.ico").exists() {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico")
            .set("ProductName", "Loft")
            .set("FileDescription", "Loft");
        res.compile().expect("failed to compile Windows resources");
    }
}
