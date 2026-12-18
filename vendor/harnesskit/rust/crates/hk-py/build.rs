fn main() {
    // macOS: a Python extension resolves the interpreter's symbols when it is loaded.
    pyo3_build_config::add_extension_module_link_args();
}
