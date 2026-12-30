//! GPU verification tests for the double-glass reflection normal unification pass.
use super::super::testgpu::{Gpu, committed};
use super::super::textures::Shape;
use super::*;

const W: u32 = 64;
const H: u32 = 32;
const ROW: u64 = 512;

/// Two nearly-parallel opposing glass pane normals with upper 8-bit roughness/flag marks.
const FRONT: u32 = 0x4075_4f4e;
const BEHIND: u32 = 0x4076_2f5c;

fn surfaces(gpu: &Gpu) -> Arc<Tex> {
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: W.into(),
        Height: H,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R32G32_UINT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let device: ID3D12Device10 = windows::core::Interface::cast(&gpu.device).unwrap();
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain default-heap 2D texture creation.
    unsafe { device.CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_COMMON, None, None, None, &mut made) }.unwrap();
    let format = DXGI_FORMAT_R32G32_UINT.0 as u32;
    let title = Shape { dimension: 3, width: W.into(), height: H, depth: 1, mips: 1, format, samples: 1, flags: 0 };
    Arc::new(Tex {
        resource: made.unwrap(),
        near: false,
        id: 1,
        title,
        format,
        casts: vec![],
        flags: 0,
        planes: 1,
        twins: [None, None],
        bytes: 0,
        in_place: None,
        laid: 0,
        used: super::super::stale::Used::now(),
    })
}

fn run(gpu: &Gpu, of: impl Fn(u32, u32) -> (u32, f32)) -> Vec<(u32, f32)> {
    let glass = surfaces(gpu);
    assert!(known(&glass));
    let bytes = ROW * u64::from(H);
    let from = committed(&gpu.device, D3D12_HEAP_TYPE_UPLOAD, bytes, D3D12_RESOURCE_FLAG_NONE);
    let back = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_FLAG_NONE);
    let footprint = D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R32G32_UINT, Width: W, Height: H, Depth: 1, RowPitch: ROW as u32 };
    // SAFETY: borrowed pointers live for the GPU copy calls.
    let rows = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { transmute_copy(r) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: footprint } },
    };
    let whole = || D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { transmute_copy(&glass.resource) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    let panes = Panes::new(&gpu.device).unwrap();
    // SAFETY: mapped upload buffer written in-bounds; lists complete synchronously before return.
    unsafe {
        let mut p = std::ptr::null_mut();
        from.Map(0, None, Some(&mut p)).unwrap();
        for i in 0..W * H {
            p.cast::<(u32, f32)>().add(i as usize).write(of(i % W, i / W));
        }
        gpu.run(|l| l.CopyTextureRegion(&whole(), 0, 0, 0, &rows(&from), None));
        gpu.run(|l| panes.record(l, &glass));
        gpu.run(|l| l.CopyTextureRegion(&rows(&back), 0, 0, 0, &whole(), None));
    }
    let word = |b: &[u8]| u32::from_le_bytes(b.try_into().unwrap());
    gpu.read_buffer(&back, 0, bytes).chunks_exact(8).map(|b| (word(&b[..4]), f32::from_bits(word(&b[4..])))).collect()
}

#[test]
fn two_panes_get_one_direction() {
    let Some(gpu) = Gpu::get() else { return };
    let patterns: [fn(u32, u32) -> bool; 3] = [
        |x, y| (x + y) % 2 == 0,
        |x, y| x % 2 == 0 && y % 2 == 1,
        |x, y| !(x % 2 == 0 && y % 2 == 1),
    ];
    patterns.into_iter().for_each(|front| one_direction(&gpu, front));
}

fn one_direction(gpu: &Gpu, front: fn(u32, u32) -> bool) {
    let inside = |x: u32, y: u32| (4..60).contains(&x) && (4..28).contains(&y);
    let of = |x: u32, y: u32| match (inside(x, y), front(x, y)) {
        (false, _) => (0, 0.0),
        (true, true) => (FRONT, 0.01098),
        (true, _) => (BEHIND | 0x0300_0000, 0.01097),
    };
    let now = run(gpu, of);
    let mut ways = std::collections::BTreeSet::new();
    for (i, &(word, depth)) in now.iter().enumerate() {
        let (x, y) = (i as u32 % W, i as u32 / W);
        let was = of(x, y);
        assert_eq!((word >> 24, depth), (was.0 >> 24, was.1), "{x} {y}");
        if (5..59).contains(&x) && (5..27).contains(&y) {
            ways.insert(word & 0xff_ffff);
        }
    }
    assert_eq!(ways.len(), 1, "{ways:x?}");
    assert!([FRONT, BEHIND].map(|w| w & 0xff_ffff).contains(ways.first().unwrap()));
    assert_eq!(gpu.complaints(), Vec::<String>::new());
}

#[test]
fn other_glass_stays_as_it_is() {
    let Some(gpu) = Gpu::get() else { return };
    let chess = |x, y| (x + y) % 2 == 0;
    let cases: [(&str, &dyn Fn(u32, u32) -> (u32, f32)); 4] = [
        ("one pane", &|_, _| (FRONT, 0.01)),
        ("a bent pane", &|x, y| (0x40_0000 + ((0x700 + 4 * y) << 12) + 0x600 + 6 * x, 0.01)),
        ("panes far behind each other", &|x, y| if chess(x, y) { (FRONT, 0.01) } else { (BEHIND, 0.008) }),
        ("panes that face different ways", &|x, y| if chess(x, y) { (FRONT, 0.01) } else { (0x4080_0800, 0.01) }),
    ];
    for (what, of) in cases {
        let now = run(&gpu, of);
        assert!(now.iter().enumerate().all(|(i, &t)| t == of(i as u32 % W, i as u32 / W)), "{what}");
    }
    assert_eq!(gpu.complaints(), Vec::<String>::new());
}
