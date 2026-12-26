use super::*;

/// Premultiplied artwork with hard edges, thin strokes, soft alpha and noise.
fn artwork(width: u32, height: u32) -> Vec<u8> {
    let mut noise = 0x9e37_79b9_u32;
    (0..width * height)
        .flat_map(|index| {
            let (x, y) = (index % width, index / width);
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            let alpha = match (x * 4 / width, y * 4 / height) {
                (0, 0) => 0,
                (3, _) => noise >> 24,
                (_, 3) => x * 255 / width,
                _ if x.is_multiple_of(5) => 0,
                _ => 255,
            };
            let channel = |shift: u32| (((noise >> shift) & 0xff) * alpha / 255) as u8;
            [channel(0), channel(8), channel(16), alpha as u8]
        })
        .collect()
}

/// The implementation this one replaces.
fn reference(pixels: &[u8], source: (u32, u32), out: (u32, u32)) -> Vec<u8> {
    let view =
        image::ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(source.0, source.1, pixels).unwrap();
    image::imageops::resize(&view, out.0, out.1, image::imageops::FilterType::Lanczos3).into_raw()
}

#[test]
fn every_dock_size_matches_the_reference_byte_for_byte() {
    let sources = [
        (16, 16),
        (20, 20),
        (32, 32),
        (48, 48),
        (64, 64),
        (100, 37),
        (256, 256),
    ];
    // 18 DIP badges at 100 % to 300 % scaling, then the dock's surface sizes.
    let sizes = [
        1, 2, 18, 23, 27, 32, 36, 45, 54, 64, 80, 96, 112, 128, 160, 192, 224, 256,
    ];
    for source in sources {
        let pixels = artwork(source.0, source.1);
        for size in sizes {
            for out in [(size, size), (size, (size * 2 / 3).max(1))] {
                let expected = reference(&pixels, source, out);
                let stride = source.0 as usize;
                assert!(
                    resize_lanczos3(&pixels, stride, source, out).as_ref() == Some(&expected),
                    "{source:?} -> {out:?}"
                );
                assert!(
                    resize::<[f32; 4]>(&pixels, stride, source, out).as_ref() == Some(&expected),
                    "portable {source:?} -> {out:?}"
                );
            }
        }
    }
}

#[test]
fn a_crop_reads_only_its_own_rectangle() {
    let (width, height) = (40_usize, 30_usize);
    let pixels = artwork(width as u32, height as u32);
    let (left, top, crop) = (7, 5, (21_u32, 25_u32));
    let copy: Vec<u8> = pixels
        .chunks(width * 4)
        .skip(top)
        .take(crop.1 as usize)
        .flat_map(|row| &row[left * 4..][..crop.0 as usize * 4])
        .copied()
        .collect();
    let view = &pixels[(top * width + left) * 4..];
    for out in [(16, 16), crop, (48, 40)] {
        assert_eq!(
            resize_lanczos3(view, width, crop, out).unwrap(),
            reference(&copy, crop, out)
        );
    }
}

#[test]
fn rounding_matches_at_the_halves() {
    for value in [
        -3.0_f32,
        0.0,
        0.499_999_97,
        0.5,
        1.499_999_9,
        1.5,
        254.499_98,
        254.5,
        255.0,
        300.0,
    ] {
        let expected = [value.clamp(0.0, 255.0).round() as u8; 4];
        assert_eq!([value; 4].to_bytes(), expected, "{value}");
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        assert_eq!(
            sse2::Quad::from_bytes([1; 4])
                .add_scaled(sse2::Quad::from_bytes([1; 4]), value - 1.0)
                .to_bytes(),
            [(1.0 + (value - 1.0)).clamp(0.0, 255.0).round() as u8; 4],
            "{value}"
        );
    }
}

#[test]
fn impossible_sizes_are_rejected() {
    let pixels = [255_u8; 16 * 4];
    assert!(resize_lanczos3(&pixels, 4, (4, 4), (2, 2)).is_some());
    assert!(resize_lanczos3(&pixels, 4, (4, 5), (2, 2)).is_none());
    assert!(resize_lanczos3(&pixels, 3, (4, 4), (2, 2)).is_none());
    assert!(resize_lanczos3(&pixels, 4, (0, 4), (2, 2)).is_none());
    assert!(resize_lanczos3(&pixels, 4, (4, 0), (2, 2)).is_none());
    assert!(resize_lanczos3(&pixels, 4, (4, 4), (0, 2)).is_none());
    assert!(resize_lanczos3(&pixels, 4, (4, 4), (2, 0)).is_none());
    assert!(resize_lanczos3(&pixels, usize::MAX, (4, 4), (2, 2)).is_none());
}
