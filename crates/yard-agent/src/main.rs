//! yard-agent: runs inside Windows PE (started by winpeshl.ini). It finds the
//! installation media served by bootyard and starts Windows Setup.

fn main() {
    println!("yard-agent {}", env!("CARGO_PKG_VERSION"));
}
