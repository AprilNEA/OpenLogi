use super::band_label;

#[test]
fn labels_follow_conventional_eq_formatting() {
    for (index, expected) in [
        (0, "20 Hz"),
        (1, "50 Hz"),
        (2, "125 Hz"),
        (3, "250 Hz"),
        (4, "500 Hz"),
        (5, "1 kHz"),
        (6, "2.5 kHz"),
        (7, "5 kHz"),
        (8, "10 kHz"),
        (9, "20 kHz"),
    ] {
        assert_eq!(band_label(index), expected, "band {index}");
    }
}
