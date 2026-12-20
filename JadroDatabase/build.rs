fn main() {
    // SQLx embeds the migration directory at compile time. Rebuild when a
    // migration is added, including when switching workspace branches.
    println!("cargo:rerun-if-changed=../migrations");
}
