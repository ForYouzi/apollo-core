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
        id: *mut u32,
    ) -> i32;
    fn apc_kitty_graphics_waiting_images(storage: Storage, out: *mut u32, len: usize) -> usize;
    fn apc_kitty_graphics_placement_parent(it: Placements, out: *mut Parent) -> i32;
    fn apc_kitty_graphics_restore_parent(
        t: ffi::Terminal,
        alternate: bool,
        child: *const PlacementKey,
        parent: *const Parent,
    );
}

/// The C structs an image and a placement are put back with: 32-bit fields only.
const IMAGE_WORDS: usize = 5;
const PLACEMENT_WORDS: usize = 14;

/// A placement by its image, its id, and 1 if the program gave it that id. Any
/// other id only means something in this terminal.
pub type PlacementKey = [u32; 3];

/// What a placement hangs on, and how many columns and rows away.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Parent {
    pub key: PlacementKey,
    pub away: [i32; 2],
}

pub struct Kept {
    /// Without a place too (`at`) if it hangs on placeholder text.
    pub placement: Placement,
    pub key: PlacementKey,
    pub parent: Option<Parent>,
}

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
    #[allow(dead_code)] // tests look through it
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
    #[allow(dead_code)] // tests look through it
    pub fn images(&self, alternate: bool) -> Vec<Image<'_>> {
        let images = self.kept_images(alternate).into_iter().map(|(mut image, kept)| {
            // One that hangs on placeholder text has no place that could be told.
            let told = kept.into_iter().filter(|k| k.placement.at.is_some() || k.parent.is_none());
            image.placements = told.map(|k| k.placement).collect();
            image
        });
        images.filter(|image| !image.placements.is_empty()).collect()
    }

    /// The same with all placements and what each hangs on, beside their image, and with
    /// the images that have none, as the program can still place them.
    pub fn kept_images(&self, alternate: bool) -> Vec<(Image<'_>, Vec<Kept>)> {
        const PLACEMENT_ITERATOR: i32 = 1;
        let (mut storage, mut it) = (ptr::null_mut(), ptr::null_mut());
        let mut images: Vec<(u64, Image<'_>, Vec<Kept>)> = Vec::new();
        let mut known = HashMap::new();
        unsafe {
            if apc_kitty_graphics_on_screen(self.raw, alternate, &mut storage) != ffi::SUCCESS
                || ghostty_kitty_graphics_placement_iterator_new(ptr::null(), &mut it) != ffi::SUCCESS
            {
                return Vec::new();
            }
            if ghostty_kitty_graphics_get(storage, PLACEMENT_ITERATOR, (&raw mut it).cast()) == ffi::SUCCESS {
                while ghostty_kitty_graphics_placement_next(it) {
                    let Some(kept) = self.placement(it, alternate) else { continue };
                    let at = *known.entry(kept.key[0]).or_insert_with(|| {
                        let (age, image) = self.image(storage, kept.key[0])?;
                        images.push((age, image, Vec::new()));
                        Some(images.len() - 1)
                    });
                    if let Some(at) = at {
                        images[at].2.push(kept);
                    }
                }
            }
            ghostty_kitty_graphics_placement_iterator_free(it);
            let mut waiting = Vec::new();
            let count = apc_kitty_graphics_waiting_images(storage, waiting.as_mut_ptr(), 0);
            waiting.resize(count, 0);
            apc_kitty_graphics_waiting_images(storage, waiting.as_mut_ptr(), waiting.len());
            images.extend(waiting.into_iter().filter_map(|id| {
                let (age, image) = self.image(storage, id)?;
                Some((age, image, Vec::new()))
            }));
        }
        images.sort_by_key(|(age, ..)| *age);
        for (.., kept) in &mut images {
            kept.sort_by_key(|k| (k.placement.at.map(|(col, row)| (row, col)), k.placement.id));
        }
        images.into_iter().map(|(_, image, kept)| (image, kept)).collect()
    }

    /// The placement `it` is at.
    unsafe fn placement(&self, it: Placements, alternate: bool) -> Option<Kept> {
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
        let mut parent = Parent::default();
        let hangs = unsafe { apc_kitty_graphics_placement_parent(it, &mut parent) } == ffi::SUCCESS;
        let key = [get(1), get(2), on.external.into()];
        (placed || placeholder || hangs).then(|| Kept { placement, key, parent: hangs.then_some(parent) })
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
    /// Last comes what hangs on what, by where the placements are in here, as those
    /// without an id get a new one. v0.0.1 skips that: its image has the id 0.
    pub fn saved_images(&self) -> Vec<u8> {
        let (mut out, mut hangs) = (Vec::new(), Vec::new());
        let mut from = 0;
        for alternate in [false, true] {
            let images = self.kept_images(alternate);
            let kept: Vec<_> = images.iter().flat_map(|(_, kept)| kept).collect();
            let places: HashMap<PlacementKey, u32> = kept.iter().zip(from..).map(|(k, at)| (k.key, at)).collect();
            for (child, parent) in kept.iter().zip(from..).filter_map(|(k, at)| Some((at, k.parent?))) {
                let place = places.get(&parent.key).copied().unwrap_or(u32::MAX);
                words(&mut hangs, &[child, place, parent.away[0] as u32, parent.away[1] as u32]);
            }
            from += kept.len() as u32;
            for (image, kept) in &images {
                let (count, bytes) = (kept.len() as u32, image.data.len() as u32);
                words(&mut out, &[alternate.into(), count, bytes]);
                words(&mut out, &[image.id, image.number, image.width, image.height, image.depth.into()]);
                for Kept { placement: p, .. } in kept {
                    let (col, row) = p.at.unwrap_or_default();
                    let ([left, top], [x, y, w, h], [cols, rows]) = (p.offset, p.crop, p.cells);
                    words(&mut out, &[image.id, p.id, p.at.is_none().into(), col as u32, row as u32]);
                    words(&mut out, &[left, top, x, y, w, h, cols, rows, p.z as u32]);
                }
                out.extend_from_slice(image.data);
            }
        }
        if !hangs.is_empty() {
            words(&mut out, &[0, 0, hangs.len() as u32]);
            words(&mut out, &[0; IMAGE_WORDS]);
            out.extend(hangs);
        }
        out
    }

    /// Puts `saved_images` of the terminal this one was restored from back, without
    /// touching the cursor or an unfinished sequence. False: they were cut short.
    pub fn restore_images(&mut self, mut saved: &[u8]) -> bool {
        let mut restored = Vec::new();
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
            if image[0] == 0 {
                self.restore_parents(&restored, data);
                continue;
            }
            let alternate = alternate != 0;
            unsafe {
                let there = apc_kitty_graphics_restore_image(self.raw, alternate, &image, data.as_ptr(), data.len())
                    == ffi::SUCCESS;
                for placement in &placements {
                    let mut id = u32::MAX; // none, if it has no place any more
                    if there {
                        apc_kitty_graphics_restore_placement(self.raw, alternate, placement, &mut id);
                    }
                    restored.push((alternate, [image[0], id, (placement[1] != 0).into()]));
                }
            }
        }
        self.trim_images();
        true
    }

    fn restore_parents(&mut self, restored: &[(bool, PlacementKey)], mut hangs: &[u8]) {
        while let Some([child, parent, col, row]) = take_words(&mut hangs) {
            let Some((alternate, child)) = restored.get(child as usize) else { continue };
            // A parent that wasn't kept is one that isn't there: its child goes as well.
            let key = restored.get(parent as usize).filter(|(on, _)| on == alternate).map_or([0; 3], |(_, key)| *key);
            let parent = Parent { key, away: [col as i32, row as i32] };
            unsafe { apc_kitty_graphics_restore_parent(self.raw, *alternate, child, &parent) };
        }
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
