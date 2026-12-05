//! Binary request/response shared by the browser workers and the offline baker.

use glam::Vec3;

use crate::game_view::{SkyCube, SkyFaces, decode_cube_faces, turn_sky};

pub(crate) const INDOOR: u32 = 0;
pub(crate) const SKY: u32 = 1;
pub(crate) const TURN: u32 = 2;

fn take<'a>(data: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, rest) = data.split_at_checked(n)?;
    *data = rest;
    Some(head)
}

fn word(data: &mut &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(take(data, 4)?.try_into().ok()?))
}

fn take_vec3(data: &mut &[u8]) -> Option<Vec3> {
    let v = Vec3::new(f32::from_bits(word(data)?), f32::from_bits(word(data)?), f32::from_bits(word(data)?));
    v.is_finite().then_some(v)
}

pub(crate) fn request(kind: u32, limit: u32, orientation: Vec3, faces: impl IntoIterator<Item: AsRef<[u8]>>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(kind.to_le_bytes());
    out.extend(limit.to_le_bytes());
    for angle in orientation.to_array() {
        out.extend(angle.to_le_bytes());
    }
    out.extend(u32::from(rustudio_core::rustudio_settings::mobile_ui()).to_le_bytes());
    for face in faces {
        let face = face.as_ref();
        out.extend((face.len() as u32).to_le_bytes());
        out.extend_from_slice(face);
    }
    out
}

fn face_layout(size: u32) -> Option<(usize, usize)> {
    if !(1..=512).contains(&size) {
        return None;
    }
    let base = 4 * (size as usize).pow(2);
    let mips = (0..u32::BITS - size.leading_zeros()).map(|level| 4 * ((size >> level) as usize).pow(2)).sum();
    Some((base, mips))
}

/// Called in a separate WASM instance in each worker, or by the offline CLI.
pub fn bake_request(mut payload: &[u8]) -> Option<Vec<u8>> {
    let kind = word(&mut payload)?;
    let limit = word(&mut payload)?;
    let orientation = take_vec3(&mut payload)?;
    let mobile = match word(&mut payload)? { 0 => false, 1 => true, _ => return None };
    let (face_len, _) = face_layout(limit)?;
    let mut faces = [&[][..]; 6];
    for face in &mut faces {
        let len = word(&mut payload)? as usize;
        *face = take(&mut payload, len)?;
    }
    if !payload.is_empty() {
        return None;
    }
    let base = match kind {
        INDOOR | SKY => {
            use rustudio_core::rustudio_settings::{mobile_ui, set_mobile_ui};
            let previous = mobile_ui();
            set_mobile_ui(mobile);
            let decoded = decode_cube_faces(faces, limit, kind == SKY);
            set_mobile_ui(previous);
            decoded?
        }
        TURN if faces.iter().all(|face| face.len() == face_len) => SkyFaces {
            size: limit,
            cube: faces.map(<[u8]>::to_vec),
        },
        _ => return None,
    };
    let (size, mips, irradiance) = turn_sky(&base, orientation);
    let capacity = 84 + mips.len() + if kind == SKY { 6 * base.cube[0].len() } else { 0 };
    let mut out = Vec::with_capacity(capacity);
    out.extend(b"RSL1");
    out.extend(kind.to_le_bytes());
    out.extend(size.to_le_bytes());
    for side in irradiance {
        for value in side.to_array() {
            out.extend(value.to_le_bytes());
        }
    }
    out.extend(mips);
    if kind == SKY {
        for face in base.cube {
            out.extend(face);
        }
    }
    Some(out)
}

pub(crate) fn read_bake(mut data: &[u8], kind: u32, limit: u32) -> Option<(Option<SkyFaces>, SkyCube)> {
    if take(&mut data, 4)? != b"RSL1" || word(&mut data)? != kind {
        return None;
    }
    let size = word(&mut data)?;
    if size > limit {
        return None;
    }
    let (base_len, face_mips) = face_layout(size)?;
    let mut irradiance = [Vec3::ZERO; 6];
    for side in &mut irradiance {
        *side = take_vec3(&mut data)?;
    }
    let mip_bytes = take(&mut data, face_mips * 6)?;
    let base = if kind == SKY {
        let faces = take(&mut data, base_len * 6)?;
        Some(SkyFaces { size, cube: std::array::from_fn(|i| faces[i * base_len..(i + 1) * base_len].to_vec()) })
    } else {
        None
    };
    data.is_empty().then(|| (base, (size, mip_bytes.to_vec(), irradiance)))
}
