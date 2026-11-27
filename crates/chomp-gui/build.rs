fn main() {
    println!("cargo:rerun-if-changed=assets/chomp-icon.ico");
    #[cfg(windows)]
    {
        // GPUI loads the window icon from resource id 1 of the executable.
        let mut res = winresource::WindowsResource::new();
        res.set_icon_with_id("assets/chomp-icon.ico", "1");
        res.set("ProductName", "Chomp");
        res.set("FileDescription", "Chomp");
        if let Err(e) = res.compile() {
            // A missing resource compiler only costs the icon, not the build.
            println!("cargo:warning=icon not embedded: {e}");
        }
    }
}
