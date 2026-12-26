use super::*;

#[test]
fn ran_matches_linear_membership_for_holes_repetitions_and_cut_lists() {
    for total in [0, 1, 4, 8, 63, 64, 65, 255, 256, 257, 511, 4096, 65537] {
        let mut order: Vec<usize> = (0..total).filter(|i| i % 3 != 2).take(700).collect();
        order.extend([0, 0, 4, usize::MAX, total]);
        order.reverse();
        let ran = Ran::new(total, &order);
        for i in 0..total {
            assert_eq!(ran.contains(i), order.contains(&i), "total={total}, i={i}");
        }
    }
}

#[test]
fn matching_count_does_not_prove_all_ran() {
    assert!(matches!(Ran::new(4, &[0, 1, 2, 3]), Ran::All));
    assert!(!Ran::new(4, &[0, 1, 1, 3]).contains(2));
    assert!(!Ran::new(6, &[0, 3, 4, 5, 5, 1]).contains(2));
}

#[test]
fn replay_order_matches_original_for_inline_and_large_tables() {
    for n in [1, 2, 7, 8, 9, 16, 64, 127, 1025] {
        let mut seen = Places::new(n);
        let mut expected = std::collections::HashMap::new();
        let mut tail = 0;
        for i in 0..n {
            let p = (1 + (i * 17) % n) as This;
            assert_eq!(seen.get(p), expected.get(&p).cloned());
            if seen.get(p).is_none() {
                let range = tail..tail + i % 4 + 1;
                tail = range.end;
                expected.insert(p, range.clone());
                seen.insert(p, range);
            }
        }
        for (p, range) in expected {
            assert_eq!(seen.get(p), Some(range));
        }
    }
}

#[test]
fn recursive_detach_and_reused_addresses_do_not_leak_old_ranges() {
    let ptr = 1usize as This;
    let mut a = Places::new(100);
    a.insert(ptr, 1..2);
    {
        let mut b = Places::new(100);
        assert_eq!(b.get(ptr), None);
        b.insert(ptr, 5..9);
        assert_eq!(a.get(ptr), Some(1..2));
    }
    drop(a);
    let c = Places::new(100);
    assert_eq!(c.get(ptr), None);
}
