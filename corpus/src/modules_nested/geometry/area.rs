//! The area of a shape, in a unit type that lives one file further down.
pub mod units;

use super::Shape;
use units::SquareUnits;

pub fn of(shape: Shape) -> SquareUnits {
    let (width, height) = shape.sides();
    SquareUnits::new(width * height)
}
