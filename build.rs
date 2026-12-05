fn main() {
    // CEF's runtime (libcef.so and friends) sits next to the binary; see run.sh.
    println!("cargo:rustc-link-arg-bins=-Wl,-rpath,$ORIGIN");
}
