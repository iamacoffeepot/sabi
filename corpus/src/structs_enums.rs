//@ expect: returns
//! Structs, enums with data, matching, niche layouts and derived comparisons.
#![no_std]

mod support;
use support::{opaque, out_bool, out_i64, out_u32};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Point {
    x: i32,
    y: i32,
}

#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Empty,
    Circle { centre: Point, radius: u32 },
    Segment(Point, Point),
    Tagged(u8, Option<&'static str>),
}

fn measure(shape: &Shape) -> i64 {
    match *shape {
        Shape::Empty => 0,
        Shape::Circle { radius, centre } if centre.x == 0 => radius as i64 * 3,
        Shape::Circle { radius, .. } => radius as i64 * 4,
        Shape::Segment(from, to) => ((to.x - from.x).abs() + (to.y - from.y).abs()) as i64,
        Shape::Tagged(tag, Some(name)) => tag as i64 + name.len() as i64,
        Shape::Tagged(tag, None) => -(tag as i64),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rp_main() -> i64 {
    let origin = Point { x: 0, y: 0 };
    let far = Point { x: opaque(-40), y: opaque(9) };
    let shapes = opaque([
        Shape::Empty,
        Shape::Circle { centre: origin, radius: 7 },
        Shape::Circle { centre: far, radius: 7 },
        Shape::Segment(origin, far),
        Shape::Tagged(200, Some("name")),
        Shape::Tagged(200, None),
    ]);
    let mut total = 0;
    for shape in &shapes {
        let measured = measure(shape);
        out_i64(measured);
        total += measured;
    }
    out_bool(shapes[1] == shapes[2]);
    out_bool(origin > far);
    out_bool(Point { y: 1, ..far } < far);
    out_u32(size_of::<Option<&u8>>() as u32 + size_of::<Option<u32>>() as u32 * 16 + size_of::<Shape>() as u32 * 256);
    let moved = Point { x: far.y, y: far.x };
    out_i64(moved.x as i64 * 1000 + moved.y as i64);
    total
}
