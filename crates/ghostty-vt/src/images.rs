//! The kitty images a terminal keeps, for whoever has to show them later.

use crate::{Terminal, ffi};
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;

/// Decoded images kept per terminal, both screens together; the oldest go first.
pub(crate) const LIMIT: u64 = 64 << 20;

type Storage = *mut c_void;
type Placements = *mut c_void;

#[repr(C)]
#[derive(Default)]
struct OnScreen {
    col: i32,
    row: i32,
    rows: u32,
    external: bool,
}

unsafe extern "C" {
    fn ghostty_kitty_graphics_get(storage: Storage, data: i32, out: *mut c_void) -> i32;
    fn ghostty_kitty_graphics_image(storage: Storage, id: u32) -> *const c_void;
    fn ghostty_kitty_graphics_image_get(image: *const c_void, data: i32, out: *mut c_void) -> i32;
    fn ghostty_kitty_graphics_placement_iterator_new(alloc: *const c_void, out: *mut Placements) -> i32;
    fn ghostty_kitty_graphics_placement_iterator_free(it: Placements);
    fn ghostty_kitty_graphics_placement_next(it: Placements) -> bool;
    fn ghostty_kitty_graphics_placement_get(it: Placements, data: i32, out: *mut c_void) -> i32;
    // From kitty-images.patch.
    fn apc_kitty_graphics_on_screen(t: ffi::Terminal, alternate: bool, out: *mut Storage) -> i32;
    fn apc_kitty_graphics_placement_on_screen(
        it: Placements,
        t: ffi::Terminal,
        alternate: bool,
        out: *mut OnScreen,
    ) -> i32;
    fn apc_kitty_graphics_trim(t: ffi::Terminal, limit: usize);
    fn apc_kitty_graphics_restore_image(
        t: ffi::Terminal,
        alternate: bool,
        image: *const [u32; IMAGE_WORDS],
        data: *const u8,
        len: usize,
    ) -> i32;
    fn apc_kitty_graphics_restore_placement(
        t: ffi::Terminal,
        alternate: bool,
        placement: *const [u32; PLACEMENT_WORDS],
    ) -> i32;
}

/// The C structs an image and a placement are put back with: 32-bit fields only.
const IMAGE_WORDS: usize = 5;
const PLACEMENT_WORDS: usize = 14;

/// An image with at least one placement. An animation is its current frame.
pub struct Image<'a> {
    pub id: u32,
    /// The program's own `I=`, or 0.
    pub number: u32,
    pub width: u32,
    pub height: u32,
    /// Bits per pixel: 24 is RGB, 32 is RGBA.
    pub depth: u8,
    pub data: &'a [u8],
    pub placements: Vec<Placement>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Placement {
    /// 0: the program gave it none.
    pub id: u32,
    /// Column and row of its top left cell. Rows of the history, above the
    /// screen, are negative. None: it shows where its placeholder text is.
    pub at: Option<(i32, i32)>,
    /// How many rows it covers.
    pub rows: u32,
    /// Pixels between that cell's corner and the image's.
    pub offset: [u32; 2],
    /// The part shown: x, y, width and height in pixels; 0 is all the rest.
    pub crop: [u32; 4],
    /// Columns and rows it was given; 0: as its pixels need.
    pub cells: [u32; 2],
    pub z: i32,
}

impl Terminal {
    /// The images on one of the two screens and in its history, oldest first.
    pub fn images(&self, alternate: bool) -> Vec<Image<'_>> {
        const PLACEMENT_ITERATOR: i32 = 1;
        let (mut storage, mut it) = (ptr::null_mut(), ptr::null_mut());
        let mut images: Vec<(u64, Image<'_>)> = Vec::new();
        let mut known = HashMap::new();
        unsafe {
            if apc_kitty_graphics_on_screen(self.raw, alternate, &mut storage) != ffi::SUCCESS
                || ghostty_kitty_graphics_placement_iterator_new(ptr::null(), &mut it) != ffi::SUCCESS
            {
                return Vec::new();
            }
            if ghostty_kitty_graphics_get(storage, PLACEMENT_ITERATOR, (&raw mut it).cast()) == ffi::SUCCESS {
                while ghostty_kitty_graphics_placement_next(it) {
                    let Some((image, placement)) = self.placement(it, alternate) else { continue };
                    let at = *known.entry(image).or_insert_with(|| {
                        images.push(self.image(storage, image)?);
                        Some(images.len() - 1)
                    });
                    if let Some(at) = at {
                        images[at].1.placements.push(placement);
                    }
                }
            }
            ghostty_kitty_graphics_placement_iterator_free(it);
        }
        images.sort_by_key(|(age, _)| *age);
        for (_, image) in &mut images {
            image.placements.sort_by_key(|p| (p.at.map(|(col, row)| (row, col)), p.id));
        }
        images.into_iter().map(|(_, image)| image).collect()
    }

    /// The placement `it` is at, and its image.
    unsafe fn placement(&self, it: Placements, alternate: bool) -> Option<(u32, Placement)> {
        const VIRTUAL: i32 = 3;
        const Z: i32 = 12;
        let get = |data: i32| {
            let mut value = 0u32;
            unsafe { ghostty_kitty_graphics_placement_get(it, data, (&raw mut value).cast()) };
            value
        };
        let (mut placeholder, mut z, mut on) = (false, 0i32, OnScreen::default());
        let placed = unsafe {
            ghostty_kitty_graphics_placement_get(it, VIRTUAL, (&raw mut placeholder).cast());
            ghostty_kitty_graphics_placement_get(it, Z, (&raw mut z).cast());
            apc_kitty_graphics_placement_on_screen(it, self.raw, alternate, &mut on) == ffi::SUCCESS
        };
        let placement = Placement {
            id: if on.external { get(2) } else { 0 },
            at: placed.then_some((on.col, on.row)),
            rows: on.rows,
            offset: [get(4), get(5)],
            crop: [get(6), get(7), get(8), get(9)],
            cells: [get(10), get(11)],
            z,
        };
        (placed || placeholder).then(|| (get(1), placement))
    }

    /// An image and how old it is. The bytes stay until `self` changes.
    unsafe fn image(&self, storage: Storage, id: u32) -> Option<(u64, Image<'_>)> {
        let image = unsafe { ghostty_kitty_graphics_image(storage, id) };
        let get = |data: i32, out: *mut c_void| unsafe {
            (ghostty_kitty_graphics_image_get(image, data, out) == ffi::SUCCESS).then_some(())
        };
        let (mut number, mut width, mut height, mut format) = (0u32, 0u32, 0u32, 0i32);
        let (mut bytes, mut len, mut age) = (ptr::null::<u8>(), 0usize, 0u64);
        get(2, (&raw mut number).cast())?;
        get(3, (&raw mut width).cast())?;
        get(4, (&raw mut height).cast())?;
        get(5, (&raw mut format).cast())?;
        get(7, (&raw mut bytes).cast())?;
        get(8, (&raw mut len).cast())?;
        get(9, (&raw mut age).cast())?;
        let depth = [24, 32].get(format as usize).copied()?; // the protocol has no other
        let data = unsafe { std::slice::from_raw_parts(bytes, len) };
        Some((age, Image { id, number, width, height, depth, data, placements: Vec::new() }))
    }

    /// An id no image has, on either screen: `from` or one below it.
    pub fn unused_image_id(&self, from: u32) -> u32 {
        let used = |id: u32| {
            [false, true].into_iter().any(|alternate| {
                let mut storage = ptr::null_mut();
                unsafe {
                    apc_kitty_graphics_on_screen(self.raw, alternate, &mut storage) == ffi::SUCCESS
                        && !ghostty_kitty_graphics_image(storage, id).is_null()
                }
            })
        };
        (1..=from).rev().find(|id| !used(*id)).unwrap_or(from)
    }

    /// The images of both screens, for `restore_images`: a snapshot leaves them out.
    pub fn saved_images(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for alternate in [false, true] {
            for image in self.images(alternate) {
                let (count, bytes) = (image.placements.len() as u32, image.data.len() as u32);
                words(&mut out, &[alternate.into(), count, bytes]);
                words(&mut out, &[image.id, image.number, image.width, image.height, image.depth.into()]);
                for p in image.placements {
                    let (col, row) = p.at.unwrap_or_default();
                    let ([left, top], [x, y, w, h], [cols, rows]) = (p.offset, p.crop, p.cells);
                    words(&mut out, &[image.id, p.id, p.at.is_none().into(), col as u32, row as u32]);
                    words(&mut out, &[left, top, x, y, w, h, cols, rows, p.z as u32]);
                }
                out.extend_from_slice(image.data);
            }
        }
        out
    }

    /// Puts `saved_images` of the terminal this one was restored from back, without
    /// touching the cursor or an unfinished sequence. False: they were cut short.
    pub fn restore_images(&mut self, mut saved: &[u8]) -> bool {
        while !saved.is_empty() {
            let Some([alternate, count, bytes]) = take_words(&mut saved) else { return false };
            let Some(image) = take_words::<IMAGE_WORDS>(&mut saved) else { return false };
            let mut placements = Vec::new();
            for _ in 0..count {
                let Some(placement) = take_words::<PLACEMENT_WORDS>(&mut saved) else { return false };
                placements.push(placement);
            }
            let Some((data, rest)) = saved.split_at_checked(bytes as usize) else { return false };
            saved = rest;
            let alternate = alternate != 0;
            unsafe {
                if apc_kitty_graphics_restore_image(self.raw, alternate, &image, data.as_ptr(), data.len())
                    == ffi::SUCCESS
                {
                    for placement in &placements {
                        apc_kitty_graphics_restore_placement(self.raw, alternate, placement);
                    }
                }
            }
        }
        self.trim_images();
        true
    }

    pub(crate) fn trim_images(&mut self) {
        unsafe { apc_kitty_graphics_trim(self.raw, LIMIT as usize) }
    }
}

fn words(out: &mut Vec<u8>, words: &[u32]) {
    words.iter().for_each(|word| out.extend(word.to_le_bytes()));
}

fn take_words<const N: usize>(bytes: &mut &[u8]) -> Option<[u32; N]> {
    let (words, rest) = bytes.split_at_checked(4 * N)?;
    *bytes = rest;
    Some(std::array::from_fn(|i| u32::from_le_bytes(words[4 * i..][..4].try_into().unwrap())))
}
