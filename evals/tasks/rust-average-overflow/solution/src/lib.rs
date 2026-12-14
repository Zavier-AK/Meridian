/// The mean of two values, rounded down.
pub fn average(a: u32, b: u32) -> u32 {
    (a & b) + ((a ^ b) >> 1)
}

#[cfg(test)]
mod tests {
    use super::average;

    #[test]
    fn small_values() {
        assert_eq!(average(2, 4), 3);
        assert_eq!(average(3, 4), 3);
    }

    #[test]
    fn large_values() {
        assert_eq!(average(u32::MAX, u32::MAX), u32::MAX);
        assert_eq!(average(u32::MAX, u32::MAX - 1), u32::MAX - 1);
    }
}
