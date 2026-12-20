//! B+tree leaves (TS-05, TS-06; rmp #122): the images of resident leaves,
//! the search inside a leaf, the decoding of its compressed entries (key
//! reconstruction from shared prefixes or field deltas), and the encoding
//! of a whole leaf. Inserts, seeks and range scans go through
//! [`super::engine::Engine`].

use super::engine::{Engine, Tree};
use crate::error::Error;
use crate::storage::btree::node::{self, Encoder, Entries, Found, Place};
use crate::storage::page::{self, PAGE_SIZE};

impl Engine {
    /// A copy of the leaf of `tree` that holds `key`, found by descending
    /// from the root through the pool.
    ///
    /// # Errors
    ///
    /// The pool's errors; a malformed inner page.
    pub fn leaf_image(&self, tree: Tree, key: &[u8]) -> Result<Vec<u8>, Error> {
        let pool = self.inner().pool();
        let mut p = tree.0.root();
        loop {
            let pin = pool.fetch(p)?;
            let g = pin.read()?;
            if node::level(&g) == 0 {
                return Ok(g.to_vec());
            }
            p = node::inner_child(&g, key)
                .ok_or_else(|| crate::api::internal("a malformed inner page"))?
                .1;
        }
    }
}

/// Whether the leaf image `img` holds `key`; `None` for a malformed leaf.
/// `buf` is scratch for key reconstruction.
#[must_use]
pub fn leaf_get(img: &[u8], key: &[u8], buf: &mut Vec<u8>) -> Option<bool> {
    node::leaf_get(img, key, buf).map(|f| matches!(f, Found::Hit(..)))
}

/// Entries of the leaf image `img`; `None` for a malformed leaf.
#[must_use]
pub fn leaf_count(img: &[u8]) -> Option<usize> {
    node::leaf_view(img).map(|v| v.count())
}

/// Decodes every entry of the leaf image `img` in key order, passing each
/// reconstructed key to `f`; the entries decoded, `None` for a malformed
/// leaf.
pub fn leaf_decode(img: &[u8], buf: &mut Vec<u8>, mut f: impl FnMut(&[u8])) -> Option<usize> {
    let mut n = 0;
    node::leaf_for_each_from(img, &[], buf, |k, _, _| {
        f(k);
        n += 1;
        true
    })?;
    Some(n)
}

/// Scratch for re-encoding leaves: decoded entries, the encoder and the
/// output page.
pub struct LeafCodec {
    entries: Entries,
    enc: Encoder,
    out: Vec<u8>,
}

impl std::fmt::Debug for LeafCodec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LeafCodec").finish_non_exhaustive()
    }
}

impl Default for LeafCodec {
    fn default() -> LeafCodec {
        LeafCodec {
            entries: Entries::default(),
            enc: Encoder::default(),
            out: vec![0; PAGE_SIZE],
        }
    }
}

impl LeafCodec {
    /// Decodes the leaf image `img` and encodes its entries again as a
    /// whole leaf (prefix or field-delta compression with restart points,
    /// TS-06); the entries written, `None` for a malformed leaf or one
    /// that does not fit again.
    pub fn reencode(&mut self, img: &[u8]) -> Option<usize> {
        node::leaf_decode(img, 0, &mut self.entries)?;
        let n = self.entries.len();
        let at = Place {
            tree: page::tree(img),
            level: 0,
            high_key: node::high_key(img),
            right: node::right(img),
        };
        node::write_leaf(&mut self.out, at, &self.entries, 0..n, &mut self.enc).then_some(n)
    }

    /// The page the last [`LeafCodec::reencode`] wrote.
    #[must_use]
    pub fn output(&self) -> &[u8] {
        &self.out
    }
}
