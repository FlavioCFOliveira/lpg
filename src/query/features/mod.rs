//! Feature gates ([TS-20] Binder, FR-GQL-002).
//!
//! [`generated::FEATURES`] lists every optional feature of the ISO
//! features insert, machine-written by the drift test in `tests.rs`
//! (`LPG_UPDATE_FEATURES=1` rewrites it). [`SUPPORTED`] lists the codes
//! the user approved on 2026-10-08 (rmp task #37: "Seis + as exigidas",
//! then "Só GG03"); every other code is a gate that fails with the
//! "feature not supported" condition: GQLSTATUS 42001 with the cause
//! 51N26 naming the code (`interfaces.md`, "GQLSTATUS codes").
//!
//! The table layout and its generator are ported from zu @ `a821319`
//! (<https://github.com/tamnd/zu>, Apache-2.0, see `LICENSE-APACHE`),
//! `crates/zu-cli/src/statement/features.rs` and
//! `crates/zu-cli/tests/statement.rs`. Adapted: the generator reads lpg's
//! copy of the insert and writes through lpg's `check_generated`.
//!
//! [TS-20]: ../../../docs/technical-spec/query-engine.md

mod generated;
#[cfg(test)]
mod tests;

use crate::error::Error;
use crate::gqlstatus::codes;

/// One optional feature of the insert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Feature {
    /// Its code, such as `GD01`.
    pub(crate) code: &'static str,
    /// The insert's description, whitespace folded.
    pub(crate) description: &'static str,
}

/// The supported optional features (TS-19 "Feature classification");
/// GQ12 and GQ13 (`OFFSET`, `LIMIT`) by the user's decision of 2026-12-13
/// (rmp #164); GQ10 (`FOR` over a list) by the coordinator's task rmp #172;
/// GD02 (label `SET` and `REMOVE`) and GD04 (`DELETE` of simple
/// expressions) by the user's requirement of 2026-12-13 (rmp #194, #195);
/// GQ18 (value query expressions) and GD03 (a `DELETE` item that is a
/// subquery) by the same requirement (rmp #198); GV50 (lists), GF10
/// (`COLLECT_LIST`), GF12 (`CARDINALITY`) and GF13 (`SIZE`) by rmp #202,
/// GQ20 (`NEXT`) by rmp #203, GQ09 (`LET`) and GQ08 (`FILTER`, which its
/// acceptance criteria use) by rmp #204, same requirement; G035, G036,
/// G038, G060 and G061 (quantified path patterns) by rmp #199, G005 and
/// G015–G020 (path search prefixes) by rmp #200, G004 (path variables),
/// GE06 (`PATH [ … ]`) and GF04 (`PATH_LENGTH`, `ELEMENTS`) by rmp #201,
/// and G043 (edge patterns pointing left or in either direction, which
/// the acceptance criteria of rmp #200 use), same requirement; every other
/// one by the user's goal of 2026-12-25, full GQL support (sprint 14), the
/// path pattern ones by rmp #570–#574 and #579.
pub(crate) const SUPPORTED: &[&str] = &[
    "G002", "G003", "G004", "G005", "G006", "G007", "G010", "G011", "G012", "G013", "G014", "G015",
    "G016", "G017", "G018", "G019", "G020", "G030", "G031", "G032", "G033", "G035", "G036", "G037",
    "G038", "G039", "G041", "G043", "G044", "G045", "G046", "G047", "G048", "G049", "G050", "G051",
    "G060", "G061", "G074", "G080", "G081", "G082", "G100", "G110", "G111", "G112", "G113", "G114",
    "G115", "GA01", "GA03", "GA04", "GA05", "GA06", "GA07", "GA08", "GA09", "GB01", "GB02", "GB03",
    "GC01", "GC02", "GC03", "GC04", "GC05", "GD01", "GD02", "GD03", "GD04", "GE01", "GE02", "GE03",
    "GE04", "GE05", "GE06", "GE07", "GE08", "GE09", "GF01", "GF02", "GF03", "GF04", "GF05", "GF06",
    "GF07", "GF10", "GF11", "GF12", "GF13", "GF20", "GG01", "GG02", "GG03", "GG04", "GG05", "GG20",
    "GG21", "GG22", "GG23", "GG24", "GG25", "GG26", "GH01", "GH02", "GL01", "GL02", "GL03", "GL04",
    "GL05", "GL06", "GL07", "GL08", "GL09", "GL10", "GL11", "GL12", "GP01", "GP02", "GP03", "GP04",
    "GP05", "GP06", "GP07", "GP08", "GP09", "GP10", "GP11", "GP12", "GP13", "GP14", "GP15", "GP16",
    "GP17", "GP18", "GQ01", "GQ02", "GQ03", "GQ04", "GQ05", "GQ06", "GQ07", "GQ08", "GQ09", "GQ10",
    "GQ11", "GQ12", "GQ13", "GQ14", "GQ15", "GQ16", "GQ17", "GQ18", "GQ19", "GQ20", "GQ21", "GQ22",
    "GQ23", "GQ24", "GS01", "GS02", "GS03", "GS04", "GS05", "GS06", "GS07", "GS08", "GS10", "GS11",
    "GS12", "GS13", "GS14", "GS15", "GS16", "GT01", "GT02", "GT03", "GV01", "GV02", "GV03", "GV04",
    "GV05", "GV06", "GV07", "GV08", "GV09", "GV10", "GV11", "GV12", "GV13", "GV14", "GV15", "GV16",
    "GV17", "GV18", "GV19", "GV20", "GV21", "GV22", "GV23", "GV24", "GV25", "GV26", "GV30", "GV31",
    "GV32", "GV35", "GV36", "GV37", "GV38", "GV39", "GV40", "GV41", "GV45", "GV46", "GV47", "GV48",
    "GV50", "GV55", "GV60", "GV61", "GV65", "GV66", "GV67", "GV68", "GV70", "GV71", "GV72", "GV90",
];

/// Every feature of the insert, in code order.
pub(crate) fn features() -> &'static [Feature] {
    generated::FEATURES
}

/// Whether `code` is a supported feature.
pub(crate) fn is_supported(code: &str) -> bool {
    SUPPORTED.contains(&code)
}

/// The "feature not supported" error of `code` (42001, cause 51N26).
pub(crate) fn unsupported(code: &str) -> Error {
    let description = features()
        .iter()
        .find(|f| f.code == code)
        .map_or("", |f| f.description);
    Error::new(
        codes::C42001,
        format!("feature {code} ({description}) is not supported"),
    )
    .caused_by(Error::new(
        codes::C51N26,
        format!("feature {code} is not supported in this version"),
    ))
}

/// Passes a supported feature; fails an unsupported one with
/// [`unsupported`].
///
/// # Errors
///
/// As above.
pub(crate) fn gate(code: &str) -> Result<(), Error> {
    if is_supported(code) {
        Ok(())
    } else {
        Err(unsupported(code))
    }
}
