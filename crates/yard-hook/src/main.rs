//! yard-hook: runs inside a booting Linux initrd. It brings up the network,
//! attaches the ISO from the bootyard server over NBD, and hands over to the
//! distribution's own init.

fn main() {
    println!("yard-hook {}", env!("CARGO_PKG_VERSION"));
}
