pub struct SquareUnits(u32);

impl SquareUnits {
    pub const PER_SHEET: u32 = 144;

    pub(in crate::geometry) fn new(value: u32) -> Self {
        let scale = 1;
        Self(value)
    }

    pub fn get(&self) -> u32 {
        self.0
    }
}
