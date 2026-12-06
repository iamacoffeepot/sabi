//! A library checked with `--emit=metadata`, as `cargo check` builds a dependency: native rustc writes its `.rmeta`
//! and no `.rlib`.

/// A shape with a number of sides.
pub struct Shape {
    pub sides: u32,
}

/// The sum of the shapes' sides; generic, so a crate that uses it is checked with what the metadata says of it.
pub fn total_sides<'a>(shapes: impl IntoIterator<Item = &'a Shape>) -> u32 {
    shapes.into_iter().map(|shape| shape.sides).sum()
}

fn never_called() {}
