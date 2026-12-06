//! Checked against the checked library, naming a field its metadata does not have: an error only the library's
//! metadata can give.
use rp_checked::Shape;

fn main() {
    let _ = Shape { side: 3 };
}
