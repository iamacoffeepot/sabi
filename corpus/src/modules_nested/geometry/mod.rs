//! Shapes. Each measure is a module in a file of its own.
pub mod area;
pub mod perimeter;

pub use area::units::SquareUnits;

#[derive(Clone, Copy)]
pub enum Shape {
    Rectangle { width: u32, height: u32 },
    Square(u32),
}

impl Shape {
    pub(crate) fn sides(self) -> (u32, u32) {
        match self {
            Shape::Rectangle { width, height } => (width, height),
            Shape::Square(side) => (side, side),
        }
    }
}
