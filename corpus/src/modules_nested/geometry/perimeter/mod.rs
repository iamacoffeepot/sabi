use crate::geometry::Shape;

pub(super) const SIDES: u32 = 4;

pub fn of(shape: Shape) -> u32 {
    let (width, height) = shape.sides();
    2 * (width + height)
}
