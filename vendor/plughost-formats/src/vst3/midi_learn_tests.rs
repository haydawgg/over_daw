use super::*;

fn drained(queue: &LiveControllers) -> Vec<u32> {
    let mut taken = Vec::new();
    queue.drain(|packed| taken.push(packed));
    taken
}

#[test]
fn controllers_queue_in_order_while_enabled_and_beyond_the_capacity_are_counted() {
    let queue = LiveControllers::new();
    queue.push(0, 1, 2);
    assert!(drained(&queue).is_empty());
    queue.set_enabled(true);
    // Filled more than once, so the slots wrap around.
    for round in 0..3u8 {
        for number in 0..CAPACITY + 2 {
            queue.push(round, 15, number as u8);
        }
        let taken = drained(&queue);
        assert_eq!(taken.len(), CAPACITY);
        assert_eq!(taken[0], u32::from(round) << 16 | 15 << 8);
        assert_eq!(taken[CAPACITY - 1], u32::from(round) << 16 | 15 << 8 | 255);
        assert_eq!(queue.take_dropped(), 2);
    }
    assert_eq!(queue.take_dropped(), 0);
}
