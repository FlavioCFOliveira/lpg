//! The Neo4j GQLSTATUS codes lpg raises where the ISO conditions insert
//! defines no condition (`interfaces.md` "GQLSTATUS codes"; rmp task #39,
//! point 5).
//!
//! Listed by hand. Each row's subcondition text is Neo4j's (R-NEO
//! `community/neo4j-gql-status/src/main/java/org/neo4j/gqlstatus/GqlStatusInfoCodes.java`
//! @ `54a7dcf`, line in the comment), and its class name is Neo4j's
//! classification of the class (`Condition.java:44-63` of the same
//! directory). The documentation of each constant links the Neo4j Status
//! Codes page of its code, checked on 2026-10-08 (22N27 and 42N25 on
//! 2026-10-11). 08N03, 08N06, 08N10 to 08N13, 22N00, 22N01, 22N03, 22N04,
//! 22N54, 22N56, 22N57, 42N00 and 42N81, of the Bolt protocol, were read at
//! `60ecacb` on 2026-12-24. The class categories 50 and 51 are not in the ISO
//! insert; Neo4j classifies both as exceptions.

use super::{Condition, GqlStatus, Severity};

macro_rules! neo4j_table {
    ($( $ix:literal $konst:ident $code:literal $class:literal $sub:literal $line:literal; )*) => {
        /// Every Neo4j code lpg raises, in code order.
        pub(crate) static CONDITIONS: &[Condition] = &[
            $( Condition {
                code: $code,
                severity: Severity::Exception,
                class: $class,
                subclass: Some($sub),
            }, )*
        ];

        /// One constant per Neo4j code: `C` followed by the code.
        pub mod codes {
            use super::GqlStatus;
            $(
                #[doc = concat!("`", $code, "` ", $class, ", ", $sub,
                    " (Neo4j `GqlStatusInfoCodes.java:", $line, "`; ",
                    "<https://neo4j.com/docs/status-codes/current/errors/gql-errors/",
                    $code, "/>).")]
                pub const $konst: GqlStatus = GqlStatus(super::super::generated::ISO_COUNT + $ix);
            )*
        }
    };
}

neo4j_table! {
    0 C08N03 "08N03" "connection exception" "failed to write to graph" 333;
    1 C08N06 "08N06" "connection exception" "protocol error" 348;
    2 C08N09 "08N09" "connection exception" "database unavailable" 352;
    3 C08N10 "08N10" "connection exception" "invalid server state" 357;
    4 C08N11 "08N11" "connection exception" "request error" 365;
    5 C08N12 "08N12" "connection exception" "failed to parse bookmark" 369;
    6 C08N13 "08N13" "connection exception" "database not up to requested bookmark" 373;
    7 C22N00 "22N00" "data exception" "unsupported value" 501;
    8 C22N01 "22N01" "data exception" "invalid type" 505;
    9 C22N03 "22N03" "data exception" "specified numeric value out of range" 524;
    10 C22N04 "22N04" "data exception" "invalid input value" 537;
    11 C22N05 "22N05" "data exception" "input failed validation" 557;
    12 C22N11 "22N11" "data exception" "invalid argument" 601;
    13 C22N27 "22N27" "data exception" "invalid entity type" 697;
    14 C22N51 "22N51" "data exception" "graph reference not found" 839;
    15 C22N54 "22N54" "data exception" "invalid map" 852;
    16 C22N56 "22N56" "data exception" "protocol message length limit overflow" 865;
    17 C22N57 "22N57" "data exception" "invalid protocol type" 872;
    18 C22N64 "22N64" "data exception" "constraint does not exist" 911;
    19 C22N69 "22N69" "data exception" "index does not exist" 938;
    20 C22N77 "22N77" "data exception" "property presence verification failed" 979;
    21 C22N78 "22N78" "data exception" "property type verification failed" 991;
    22 C22N79 "22N79" "data exception" "property uniqueness constraint violated" 1003;
    23 C25N03 "25N03" "invalid transaction state" "concurrent access violation" 1457;
    24 C25N05 "25N05" "invalid transaction state" "transaction closed" 1466;
    25 C25N11 "25N11" "invalid transaction state" "conflicting transaction state" 1483;
    26 C25N14 "25N14" "invalid transaction state" "transaction termination client error" 1497;
    27 C42N00 "42N00" "syntax error or access rule violation" "graph reference not found" 2106;
    28 C42N02 "42N02" "syntax error or access rule violation" "writing in read access mode" 2052;
    29 C42N08 "42N08" "syntax error or access rule violation" "no such procedure" 2090;
    30 C42N11 "42N11" "syntax error or access rule violation" "graph reference already exists" 2150;
    31 C42N25 "42N25" "syntax error or access rule violation" "missing YIELD" 2224;
    32 C42N48 "42N48" "syntax error or access rule violation" "no such function" 2341;
    33 C42N81 "42N81" "syntax error or access rule violation" "missing request parameter" 2613;
    34 C42NFF "42NFF" "syntax error or access rule violation" "permission/access denied" 2797;
    35 C50N00 "50N00" "general processing exception" "internal error" 2812;
    36 C50N05 "50N05" "general processing exception" "deadlock detected" 2833;
    37 C51N26 "51N26" "system configuration or operation exception" "not supported in this version" 3118;
    38 C51N40 "51N40" "system configuration or operation exception" "unable to start database" 3196;
    39 C51N41 "51N41" "system configuration or operation exception" "admin operation failed" 3201;
    40 C51N66 "51N66" "system configuration or operation exception" "resource exhaustion" 3347;
    41 C51N72 "51N72" "system configuration or operation exception" "memory pool out of memory" 3380;
    42 C51N73 "51N73" "system configuration or operation exception" "transaction memory limit reached" 3387;
}
