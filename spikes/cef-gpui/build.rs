fn main() {
    // cef-dll-sys copies libcef.so and its resources next to the binary.
    println!("cargo:rustc-link-arg-bins=-Wl,-rpath,$ORIGIN");
}
