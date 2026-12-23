//! `LARP_MESH_PACK_HALVES`: a mesh program's vertex keeps the console's size.
//!
//! The console exports 16-bit attributes two to a dword; the translation
//! gives each half an own 32-bit float, so a vertex takes up to twice the
//! output memory. NVIDIA's cards reserve that memory for the DECLARED vertex
//! count of a group and only for what the pixel stage reads. With 128
//! vertices three groups of up to [`LIMIT`] scalars a vertex fit one shader
//! module, but only two of more, which doubles the time of small draws
//! (measured on GA106). It counts scalars: native 16-bit outputs, constants
//! and duplicates take a whole one each.
//!
//! [`plan`] names, for a pair over the limit, as few elements as bring it
//! under. Under [`with_packed`] both stages declare those as flat `uint`s of
//! half the columns: the mesh stage stores the console's dword as it is, the
//! pixel stage unpacks the halves of the three vertices and weighs them with
//! `SV_Barycentrics`, as for elements read per vertex. The vertex values are
//! the same bits; the interpolation is ours in place of the hardware's.

use std::cell::RefCell;

use super::container::SigElement;
use crate::ShaderError;
use crate::dxbc::{Container, FourCC, u32_at};

/// The most scalars a vertex may keep.
pub(crate) const LIMIT: u32 = 47;

/// What `SV_Barycentrics` takes of the vertex, in scalars (measured).
const BARYCENTRICS: u32 = 1;

/// Name and semantic index of an element.
pub(crate) type Packed = Vec<(String, u32)>;

thread_local! {
    static PACKED: RefCell<Packed> = const { RefCell::new(Vec::new()) };
}

/// Runs `f` with the elements `packed` translated two halves to a dword.
pub(crate) fn with_packed<T>(packed: &Packed, f: impl FnOnce() -> T) -> T {
    struct Restore(Packed);
    impl Drop for Restore {
        fn drop(&mut self) {
            PACKED.replace(std::mem::take(&mut self.0));
        }
    }
    let _restore = Restore(PACKED.replace(packed.clone()));
    f()
}

/// Whether `e` is translated packed.
pub(crate) fn is_packed(e: &SigElement) -> bool {
    e.kind == 0
        && e.half
        && PACKED.with_borrow(|p| p.iter().any(|(n, i)| *i == e.index && n.eq_ignore_ascii_case(&e.name)))
}

/// Declares the packed elements among `elements` as what the code stores and
/// reads: flat `uint`s, two halves to a column (`usage` counts these already).
pub(crate) fn declare(elements: &mut [SigElement]) {
    for e in elements.iter_mut().filter(|e| is_packed(e)) {
        e.cols = e.cols.div_ceil(2);
        e.comp = 5;
        e.interp = 1;
    }
}

/// The interpolation modes of a translated container's inputs, from `PSV0`.
fn input_modes(psv: &[u8]) -> Option<Vec<(String, u32, u8)>> {
    let word = |at: usize| Some(u32::from_le_bytes(psv.get(at..at + 4)?.try_into().ok()?) as usize);
    let info = word(0)?;
    let inputs = usize::from(*psv.get(4 + 28)?);
    let mut at = 4 + info;
    let bindings = word(at)?;
    at += 4;
    if bindings != 0 {
        at += 4 + bindings.checked_mul(word(at)?)?;
    }
    let strings = at + 4;
    at = strings + word(at)?;
    let indices = at + 4;
    at = indices + 4 * word(at)?;
    let mut out = Vec::with_capacity(inputs);
    if inputs != 0 {
        let stride = word(at)?;
        at += 4;
        for i in 0..inputs {
            let e = at + i * stride;
            let name = psv.get(strings + word(e)?..)?.split(|&b| b == 0).next()?;
            let index = word(indices + 4 * word(e + 4)?)?;
            out.push((String::from_utf8_lossy(name).into_owned(), index as u32, *psv.get(e + 13)?));
        }
    }
    Some(out)
}

/// A translated container's signature elements with their `usage` read.
fn elements(bytes: &[u8], part: FourCC) -> Result<Vec<SigElement>, ShaderError> {
    let c = Container::parse(bytes)?;
    let Some(part) = c.part(part) else { return Ok(Vec::new()) };
    let mut elements = super::signature(part.data)?;
    let base = u32_at(part.data, 4)? as usize;
    for (i, e) in elements.iter_mut().enumerate() {
        e.usage = part.data.get(base + 32 * i + 25).ok_or(ShaderError::Malformed("missing usage"))? >> e.col;
    }
    Ok(elements)
}

fn same(a: &SigElement, b: &SigElement) -> bool {
    a.kind == b.kind && a.index == b.index && a.name.eq_ignore_ascii_case(&b.name)
}

/// The components of output `o` the pixel stage reads.
fn read(inputs: &[SigElement], o: &SigElement) -> u8 {
    inputs.iter().find(|i| same(i, o)).map_or(0, |i| i.usage & ((1 << o.cols) - 1))
}

/// The scalars a vertex keeps: system values, and what the pixel stage reads.
fn kept(outputs: &[SigElement], inputs: &[SigElement]) -> u32 {
    outputs
        .iter()
        .map(|o| if o.kind == 0 { read(inputs, o).count_ones() } else { u32::from(o.cols) })
        .sum()
}

/// Whether a vertex of the translated pair keeps more than `limit` scalars.
pub(crate) fn over(mesh: &[u8], pixel: &[u8], limit: u32) -> Result<bool, ShaderError> {
    Ok(kept(&elements(mesh, FourCC::OSG1)?, &elements(pixel, FourCC::ISG1)?) > limit)
}

/// Whether both stages declare the attributes they share alike (packed or not).
pub(crate) fn agree(mesh: &[u8], pixel: &[u8]) -> Result<bool, ShaderError> {
    let (outputs, inputs) = (elements(mesh, FourCC::OSG1)?, elements(pixel, FourCC::ISG1)?);
    Ok(inputs.iter().all(|i| outputs.iter().find(|o| same(i, o)).is_none_or(|o| o.comp == i.comp)))
}

/// Whether the mesh stage writes every attribute the pixel stage reads. A mesh
/// program too large for D3D12's output limit translates alone to a form without
/// attributes ([`super::link_mesh`]), whatever pixel stage it goes with.
pub(crate) fn fed(mesh: &[u8], pixel: &[u8]) -> Result<bool, ShaderError> {
    let (outputs, inputs) = (elements(mesh, FourCC::OSG1)?, elements(pixel, FourCC::ISG1)?);
    Ok(inputs.iter().filter(|i| i.kind == 0).all(|i| outputs.iter().any(|o| same(i, o))))
}

/// The elements to pack so that a vertex of the pair keeps at most `limit`
/// scalars: none if it does already, or if packing cannot bring it there.
/// `original` and `pixel_original` are the title's containers, `mesh` and
/// `pixel` their translations.
pub(crate) fn plan(
    original: &[u8], mesh: &[u8], pixel_original: &[u8], pixel: &[u8], limit: u32,
) -> Result<Packed, ShaderError> {
    let outputs = elements(mesh, FourCC::OSG1)?;
    let inputs = elements(pixel, FourCC::ISG1)?;
    let mut kept = kept(&outputs, &inputs);
    if kept <= limit {
        return Ok(Vec::new());
    }
    let ps = Container::parse(pixel)?;
    let modes = ps
        .part(FourCC::PSV0)
        .and_then(|p| input_modes(p.data))
        .ok_or(ShaderError::Malformed("no pixel input modes"))?;
    if !inputs.iter().any(|i| i.kind == 28) {
        kept += BARYCENTRICS;
    }
    // Rows of the title's signature two halves to a dword on both sides.
    let packed_rows = |container: &[u8], part: FourCC| -> Result<(Vec<SigElement>, Vec<u32>), ShaderError> {
        let c = Container::parse(container)?;
        let elements = c.part(part).map_or(Ok(Vec::new()), |p| super::signature(p.data))?;
        let native = super::translated_program(&c)?;
        let rows = super::lower::packed_rows(&native.io, &elements);
        Ok((elements, rows))
    };
    let (title_outputs, output_rows) = packed_rows(original, FourCC::OSG1)?;
    let (title_inputs, input_rows) = packed_rows(pixel_original, FourCC::ISG1)?;
    let whole = |elements: &[SigElement], rows: &[u32], o: &SigElement| {
        elements.iter().any(|e| {
            same(e, o) && e.half && e.cols == o.cols && e.row.is_some_and(|r| rows.contains(&r))
        })
    };
    // By signature row: the elements of a row are interpolated one way.
    let mut rows: Vec<(u32, u32, Vec<&SigElement>)> = Vec::new();
    for o in outputs.iter().filter(|o| o.kind == 0) {
        let Some(row) = o.row else { continue };
        let read = read(&inputs, o);
        let dwords = (0..o.cols.div_ceil(2)).filter(|k| read >> (2 * k) & 3 != 0).count() as u32;
        let saved = read.count_ones() - dwords;
        match rows.iter_mut().find(|r| r.0 == row) {
            Some(r) => {
                r.1 += saved;
                r.2.push(o);
            }
            None => rows.push((row, saved, vec![o])),
        }
    }
    rows.retain(|(_, saved, of)| {
        *saved != 0
            && of.iter().all(|&o| {
                whole(&title_outputs, &output_rows, o)
                    && whole(&title_inputs, &input_rows, o)
                    && modes.iter().any(|(n, i, mode)| {
                        *mode == 2 && *i == o.index && n.eq_ignore_ascii_case(&o.name)
                    })
            })
    });
    // The rows that save most first; then a row is left out if the others do.
    rows.sort_by_key(|r| (std::cmp::Reverse(r.1), r.0));
    let mut taken = Vec::new();
    for r in rows {
        if kept <= limit {
            break;
        }
        kept -= r.1;
        taken.push(r);
    }
    if kept > limit {
        return Ok(Vec::new());
    }
    let mut spare = limit - kept;
    taken.retain(|r| {
        let needed = r.1 > spare;
        if !needed {
            spare -= r.1;
        }
        needed
    });
    Ok(taken
        .into_iter()
        .flat_map(|r| r.2)
        .map(|o| (o.name.clone(), o.index))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::super::container::{Psv, psv};
    use super::*;

    fn element(name: &str, index: u32, kind: u8, cols: u8, usage: u8, interp: u8) -> SigElement {
        SigElement {
            name: name.into(),
            index,
            kind,
            comp: 9,
            interp,
            row: Some(index),
            col: 0,
            cols,
            usage,
            half: kind == 0,
        }
    }

    /// System values count whole, attributes by what the pixel stage reads of
    /// them; what it does not declare costs nothing.
    #[test]
    fn a_vertex_keeps_what_the_pixel_stage_reads() {
        let outputs = [
            element("SV_Position", 0, 3, 4, 0xf, 4),
            element("TEXCOORD", 1, 0, 4, 0xf, 2),
            element("TEXCOORD", 2, 0, 3, 0x7, 2),
            element("COLOR", 3, 0, 4, 0xf, 2),
        ];
        let inputs = [element("SV_Position", 0, 3, 4, 0x3, 4), element("texcoord", 1, 0, 4, 0b1011, 2), element("TEXCOORD", 2, 0, 3, 0, 2)];
        assert_eq!(kept(&outputs, &inputs), 4 + 3);
        assert_eq!(kept(&outputs, &[]), 4);
    }

    /// Packed elements alone change, to flat dwords of two halves, and only
    /// under [`with_packed`].
    #[test]
    fn packed_elements_are_declared_as_flat_dwords() {
        let mut elements = [element("TEXCOORD", 1, 0, 3, 0b11, 2), element("TEXCOORD", 2, 0, 4, 0xf, 2)];
        with_packed(&vec![("texcoord".into(), 1)], || declare(&mut elements));
        assert_eq!((elements[0].cols, elements[0].comp, elements[0].interp), (2, 5, 1));
        assert_eq!((elements[1].cols, elements[1].comp, elements[1].interp), (4, 9, 2));
        declare(&mut elements);
        assert_eq!(elements[1].cols, 4);
        let mut whole = element("TEXCOORD", 1, 0, 4, 0xf, 2);
        whole.half = false;
        with_packed(&vec![("TEXCOORD".into(), 1)], || assert!(!is_packed(&whole)));
    }

    /// The modes read back from the `PSV0` the translator writes.
    #[test]
    fn input_modes_come_from_the_runtime_info() {
        let inputs = [
            element("SV_Position", 0, 3, 4, 0xf, 4),
            element("TEXCOORD", 5, 0, 4, 0xf, 2),
            element("COLOR", 3, 0, 1, 1, 1),
        ];
        let part = psv(&Psv {
            stage: 0,
            flag: false,
            inputs: &inputs,
            outputs: &[],
            prims: &[],
            mesh: None,
            geometry: None,
            bindings: &[],
            threads: [0; 3],
            wave_size: None,
            deps: None,
        });
        let modes = input_modes(&part).expect("readable");
        assert_eq!(modes[1], ("TEXCOORD".to_owned(), 5, 2));
        assert_eq!(modes[2], ("COLOR".to_owned(), 3, 1));
        assert_eq!(modes.len(), 3);
        assert!(input_modes(&part[..60]).is_none());
    }
}
