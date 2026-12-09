//! Ported from `src/hoi4_agent_tools/map/relief/grid.ts`.
//!
//! Raster helpers for relief and hydrology synthesis: bilinear sampling, chamfer distances,
//! component labelling and a packed binary heap. All results are deterministic.

use super::math::SQRT2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridSize {
    pub width: usize,
    pub height: usize,
}

/// Cell kinds used throughout the synthesis: the same codes as the world generator.
pub const SEA: u8 = 0;
pub const LAND: u8 = 1;
pub const LAKE: u8 = 2;

/// Bilinear sample at continuous cell coordinates; cell centres lie on integers. Clamped at the border.
pub fn bilinear(field: &[f32], width: usize, height: usize, u: f64, v: f64) -> f64 {
    let wl = width as f64 - 1.0;
    let hl = height as f64 - 1.0;
    let fu = if u < 0.0 {
        0.0
    } else if u > wl {
        wl
    } else {
        u
    };
    let fv = if v < 0.0 {
        0.0
    } else if v > hl {
        hl
    } else {
        v
    };
    let x0 = fu.floor() as usize;
    let y0 = fv.floor() as usize;
    let x1 = if x0 + 1 < width { x0 + 1 } else { x0 };
    let y1 = if y0 + 1 < height { y0 + 1 } else { y0 };
    let tx = fu - x0 as f64;
    let ty = fv - y0 as f64;
    let a = f64::from(field[y0 * width + x0]);
    let b = f64::from(field[y0 * width + x1]);
    let c = f64::from(field[y1 * width + x0]);
    let d = f64::from(field[y1 * width + x1]);
    a + (b - a) * tx + (c - a) * ty + (a - b - c + d) * tx * ty
}

/// Euclidean-like distance in cells from every cell to the nearest cell where `source` is non-zero,
/// by a two-pass chamfer with weights 1 and sqrt(2). Cells farther than `limit` hold `limit`
/// (TS default `limit = 65_535`).
pub fn chamfer_distance(source: &[u8], width: usize, height: usize, limit: f64) -> Vec<f32> {
    let limit_f32 = limit as f32;
    let mut distance: Vec<f32> = (0..width * height).map(|index| if source[index] != 0 { 0.0 } else { limit_f32 }).collect();
    let at = |distance: &[f32], index: usize| f64::from(distance[index]);
    for y in 0..height {
        for x in 0..width {
            let index = y * width + x;
            let mut best = at(&distance, index);
            if best == 0.0 {
                continue;
            }
            if x > 0 {
                best = best.min(at(&distance, index - 1) + 1.0);
            }
            if y > 0 {
                best = best.min(at(&distance, index - width) + 1.0);
                if x > 0 {
                    best = best.min(at(&distance, index - width - 1) + SQRT2);
                }
                if x < width - 1 {
                    best = best.min(at(&distance, index - width + 1) + SQRT2);
                }
            }
            distance[index] = best as f32;
        }
    }
    for y in (0..height).rev() {
        for x in (0..width).rev() {
            let index = y * width + x;
            let mut best = at(&distance, index);
            if best == 0.0 {
                continue;
            }
            if x < width - 1 {
                best = best.min(at(&distance, index + 1) + 1.0);
            }
            if y < height - 1 {
                best = best.min(at(&distance, index + width) + 1.0);
                if x < width - 1 {
                    best = best.min(at(&distance, index + width + 1) + SQRT2);
                }
                if x > 0 {
                    best = best.min(at(&distance, index + width - 1) + SQRT2);
                }
            }
            distance[index] = (if best > limit { limit } else { best }) as f32;
        }
    }
    distance
}

/// Offsets of the eight neighbours: east, south-east, south, south-west, west, north-west, north, north-east.
pub const NEIGHBOUR_DX: [i32; 8] = [1, 1, 0, -1, -1, -1, 0, 1];
pub const NEIGHBOUR_DY: [i32; 8] = [0, 1, 1, 1, 0, -1, -1, -1];
pub const NEIGHBOUR_LENGTH: [f64; 8] = [1.0, SQRT2, 1.0, SQRT2, 1.0, SQRT2, 1.0, SQRT2];

/// The result of `label_components`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Components {
    /// Per-cell component index, -1 outside any component.
    pub label: Vec<i32>,
    pub sizes: Vec<usize>,
    /// One seed cell of each component: the first in row-major order.
    pub seeds: Vec<usize>,
}

/// Four-connected components of cells for which `inside` is true. Returns the per-cell component
/// index (-1 outside any component), the component sizes and one seed cell of each.
pub fn label_components(width: usize, height: usize, mut inside: impl FnMut(usize) -> bool) -> Components {
    let total = width * height;
    let mut label = vec![-1_i32; total];
    let mut sizes = Vec::new();
    let mut seeds = Vec::new();
    let mut queue = vec![0_usize; total];
    for start in 0..total {
        if label[start] != -1 || !inside(start) {
            continue;
        }
        let id = sizes.len() as i32;
        let mut head = 0;
        let mut tail = 0;
        queue[tail] = start;
        tail += 1;
        label[start] = id;
        while head < tail {
            let cell = queue[head];
            head += 1;
            let x = cell % width;
            if x > 0 && label[cell - 1] == -1 && inside(cell - 1) {
                label[cell - 1] = id;
                queue[tail] = cell - 1;
                tail += 1;
            }
            if x < width - 1 && label[cell + 1] == -1 && inside(cell + 1) {
                label[cell + 1] = id;
                queue[tail] = cell + 1;
                tail += 1;
            }
            if cell >= width && label[cell - width] == -1 && inside(cell - width) {
                label[cell - width] = id;
                queue[tail] = cell - width;
                tail += 1;
            }
            if cell + width < total && label[cell + width] == -1 && inside(cell + width) {
                label[cell + width] = id;
                queue[tail] = cell + width;
                tail += 1;
            }
        }
        sizes.push(tail);
        seeds.push(start);
    }
    Components { label, sizes, seeds }
}

/// A packed binary min-heap of (key, id) pairs. Ties on the key are broken by the smaller id, so the
/// pop order never depends on insertion history.
///
/// Keys are stored as `f32` (a `Float32Array` in TS) but a pushed key is compared unrounded while
/// it sifts up, exactly as TS compares the number before storing it.
#[derive(Debug, Clone)]
pub struct MinHeap {
    keys: Vec<f32>,
    ids: Vec<i32>,
    length: usize,
    /// The key of the entry returned by the last `pop`.
    pub pop_key: f64,
}

impl MinHeap {
    pub fn new(capacity: usize) -> Self {
        Self { keys: vec![0.0; capacity], ids: vec![0; capacity], length: 0, pop_key: 0.0 }
    }

    pub fn len(&self) -> usize {
        self.length
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    pub fn clear(&mut self) {
        self.length = 0;
    }

    pub fn push(&mut self, key: f64, id: i32) {
        if self.length == self.keys.len() {
            // Lazy-deletion searches push a cell more than once: grow instead of dropping entries.
            // (A zero-capacity TS heap cannot grow and loses entries; this one grows to one slot.)
            let grown = (self.keys.len() * 2).max(1);
            self.keys.resize(grown, 0.0);
            self.ids.resize(grown, 0);
        }
        let mut index = self.length;
        self.length += 1;
        while index > 0 {
            let parent = (index - 1) >> 1;
            let parent_key = f64::from(self.keys[parent]);
            if !(key < parent_key || (key == parent_key && id < self.ids[parent])) {
                break;
            }
            self.keys[index] = self.keys[parent];
            self.ids[index] = self.ids[parent];
            index = parent;
        }
        self.keys[index] = key as f32;
        self.ids[index] = id;
    }

    /// Remove and return the id of the smallest entry; `pop_key` holds its key. The heap must not
    /// be empty (TS callers check `length` first).
    pub fn pop(&mut self) -> i32 {
        assert!(self.length > 0, "MinHeap::pop on an empty heap");
        let top_id = self.ids[0];
        self.pop_key = f64::from(self.keys[0]);
        self.length -= 1;
        let length = self.length;
        if length == 0 {
            return top_id;
        }
        let key = self.keys[length];
        let id = self.ids[length];
        let mut index = 0;
        while index * 2 + 1 < length {
            let mut child = index * 2 + 1;
            if child + 1 < length {
                let right = self.keys[child + 1];
                let left = self.keys[child];
                if right < left || (right == left && self.ids[child + 1] < self.ids[child]) {
                    child += 1;
                }
            }
            let child_key = self.keys[child];
            if !(child_key < key || (child_key == key && self.ids[child] < id)) {
                break;
            }
            self.keys[index] = child_key;
            self.ids[index] = self.ids[child];
            index = child;
        }
        self.keys[index] = key;
        self.ids[index] = id;
        top_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bilinear_interpolates_and_clamps() {
        let field = [0.0_f32, 1.0, 2.0, 3.0];
        assert_eq!(bilinear(&field, 2, 2, 0.5, 0.5), 1.5);
        assert_eq!(bilinear(&field, 2, 2, -3.0, 9.0), 2.0);
        assert_eq!(bilinear(&field, 2, 2, 1.0, 0.0), 1.0);
    }

    #[test]
    fn chamfer_distance_uses_one_and_sqrt_two() {
        let mut source = vec![0_u8; 25];
        source[12] = 1;
        let d = chamfer_distance(&source, 5, 5, 65_535.0);
        assert_eq!(d[12], 0.0);
        assert_eq!(d[13], 1.0);
        assert_eq!(d[18], SQRT2 as f32);
        assert_eq!(d[14], 2.0);
        // Each pass stores into f32 before the next step adds to it.
        let two_diagonals = (f64::from(SQRT2 as f32) + SQRT2) as f32;
        assert_eq!(d[24], two_diagonals);
        assert_eq!(d[4], two_diagonals);
        let capped = chamfer_distance(&source, 5, 5, 1.5);
        assert_eq!(capped[14], 1.5);
        assert_eq!(chamfer_distance(&[0, 0], 2, 1, 65_535.0), vec![65_535.0, 65_535.0]);
    }

    #[test]
    fn components_are_four_connected() {
        // 1 1 0
        // 0 0 1
        // 1 0 1
        let cells = [1, 1, 0, 0, 0, 1, 1, 0, 1];
        let c = label_components(3, 3, |i| cells[i] == 1);
        assert_eq!(c.label, vec![0, 0, -1, -1, -1, 1, 2, -1, 1]);
        assert_eq!(c.sizes, vec![2, 2, 1]);
        assert_eq!(c.seeds, vec![0, 5, 6]);
    }

    #[test]
    fn min_heap_pops_by_key_then_id_and_grows() {
        let mut heap = MinHeap::new(1);
        for (key, id) in [(3.0, 7), (1.0, 9), (1.0, 2), (2.0, 5), (1.0, 4), (0.5, 100)] {
            heap.push(key, id);
        }
        assert_eq!(heap.len(), 6);
        let mut order = Vec::new();
        while !heap.is_empty() {
            let id = heap.pop();
            order.push((heap.pop_key, id));
        }
        assert_eq!(order, vec![(0.5, 100), (1.0, 2), (1.0, 4), (1.0, 9), (2.0, 5), (3.0, 7)]);
        let mut zero = MinHeap::new(0);
        zero.push(1.0, 1);
        assert_eq!(zero.pop(), 1);
    }

    #[test]
    fn min_heap_compares_the_unrounded_pushed_key() {
        // 0.1 rounds up as f32; pushed second with a larger id it still sifts above the stored
        // f32 copy of itself because the unrounded key is smaller.
        let mut heap = MinHeap::new(4);
        heap.push(0.1, 5);
        heap.push(0.1, 9);
        assert_eq!(heap.pop(), 9);
        assert_eq!(heap.pop_key, f64::from(0.1_f32));
    }
}
