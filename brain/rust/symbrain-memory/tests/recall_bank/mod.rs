//! Deterministic recall-quality bank (#1439).
//!
//! One fixed haystack and one case list, shared by the three memory search
//! entry points: the MCP `memory_search` tool, `symbrain memory search` and the
//! context assembler. Every case names the memory that must appear in the top
//! `k`; a ranking change in any of the three arms shows up as a failing case.
//!
//! **What this measures.** The bank runs on the deterministic hash-fallback
//! embedding (a bag-of-words vector), so it measures retrieval *plumbing*:
//! candidate selection, lexical fusion, the per-entry-point filters and their
//! agreement. It does not measure semantic quality — a hash vector cannot
//! recognise a paraphrase, so no case here depends on synonyms. Real
//! embedding models are out of scope by design (see #1439).
//!
//! **Vector-only reach (#1441).** The MCP handler fuses a lexical and a vector
//! arm, so every case is reachable there. `symbrain memory search` and the
//! context assembler still run the vector arm alone, and that arm only reads
//! the LSH buckets within two bit flips of the query hash. A case whose query
//! lands further away is unreachable for those two entry points today; those
//! cases say so (`vector_only: false`) and their tests assert the current
//! outcome instead of hiding it. Flipping the flag is the acceptance check for
//! the #1441 fix.
//!
//! The decoys are deliberately near-misses: each case has at least two
//! memories that share a domain word with the query (rollout/rollout, Berlin/
//! Berlin, certificate/rotation) so a naive substring or single-arm search
//! returns them ahead of the target.

/// One case: a query, the memory it must reach, and how deep to look.
pub struct Case {
    /// Stable case name, used in assertion messages.
    pub name: &'static str,
    /// The query text.
    pub query: &'static str,
    /// The memory that must be ranked inside `top_k`.
    pub expected: &'static str,
    /// Depth the memory must reach (1-based).
    pub top_k: usize,
    /// Whether the vector-only arms (CLI search, context retrieval) can reach
    /// the target today; see the module docs on #1441.
    pub vector_only: bool,
}

/// The haystack: `(id, content)` in insertion order.
///
/// Ids are stable so a failure message is readable; the store assigns its own
/// ids at write time, and the tests map content back to these names.
pub const HAYSTACK: &[(&str, &str)] = &[
    (
        "mem-01",
        "Release checklist notes for the desktop app were updated after the review.",
    ),
    (
        "mem-02",
        "Deployment pipeline for the staging cluster runs on every merge.",
    ),
    (
        "mem-03",
        "Team meeting notes about the quarterly budget and the hiring plan.",
    ),
    (
        "mem-04",
        "Warehouse sensor calibration happens every second Wednesday.",
    ),
    (
        "mem-05",
        "The knowledge base article about onboarding was rewritten.",
    ),
    (
        "mem-06",
        "Notes from the security review of the token handling.",
    ),
    (
        "mem-07",
        "Quarzblau rollout checklist: freeze the build, verify the rollout checklist and inform support.",
    ),
    (
        "mem-08",
        "Rollout checklist template for internal tooling migrations.",
    ),
    (
        "mem-09",
        "Checklist for the release notes and the changelog entry.",
    ),
    (
        "mem-10",
        "Rollout of the new dashboard was delayed by a week.",
    ),
    (
        "mem-11",
        "Pump maintenance notes for the heating system in building four.",
    ),
    (
        "mem-12",
        "Kaltstart Verhalten: die Wärmepumpe braucht nach dem Kaltstart zwei Minuten.",
    ),
    ("mem-13", "Wärmepumpe filter change interval is six months."),
    (
        "mem-14",
        "Heating system diagnostics from the facility team.",
    ),
    (
        "mem-15",
        "Das Verhalten der Anlage bei niedrigen Temperaturen ist dokumentiert.",
    ),
    (
        "mem-16",
        "Proxy sidecar rollout for the edge workers is finished.",
    ),
    (
        "mem-17",
        "Upstream timeout defaults were discussed in the platform sync.",
    ),
    (
        "mem-18",
        "Load balancer tuning guide for the ingress layer.",
    ),
    (
        "mem-19",
        "Nginx upstream timeout tuning: keep proxy_read_timeout at sixty seconds.",
    ),
    (
        "mem-20",
        "Certificate rotation for the internal CA is automated.",
    ),
    (
        "mem-21",
        "ADF routines for the legacy import job were removed.",
    ),
    (
        "mem-22",
        "ADF-77 certificate rotation window is the first Tuesday of the quarter.",
    ),
    ("mem-23", "Rotation of signing keys needs two approvals."),
    (
        "mem-24",
        "Forklift inspection sheet lives in the maintenance binder.",
    ),
    (
        "mem-25",
        "Warehouse operations handbook: the forklift battery charging schedule depends on the shift plan and the dock assignment, plus the monthly audit of the charging schedule records.",
    ),
    (
        "mem-26",
        "Shift plan for the logistics team is published on Fridays.",
    ),
    (
        "mem-27",
        "Dock assignment changed for the evening delivery slot.",
    ),
    ("mem-28", "Battery replacement budget was approved."),
    (
        "mem-29",
        "Autovacuum settings were left at the defaults last year.",
    ),
    (
        "mem-30",
        "Postgres upgrade window for the analytics replica.",
    ),
    (
        "mem-31",
        "Postgres vacuum autovacuum threshold should be lowered for the queue table.",
    ),
    ("mem-32", "Query planner statistics are refreshed nightly."),
    (
        "mem-33",
        "Office move planning started with a survey of the floors.",
    ),
    (
        "mem-34",
        "Berlin office move date is set for the second week of March.",
    ),
    ("mem-35", "Berlin team lunch rotates between three places."),
    ("mem-36", "Moving company quotes were collected."),
    (
        "mem-37",
        "Credential sync between the two stores uses a relay.",
    ),
    (
        "mem-38",
        "Symvault token rotation must happen before the quarterly audit.",
    ),
    (
        "mem-39",
        "Symvault entries are encrypted at rest with a per-entry key.",
    ),
    ("mem-40", "Quarterly audit checklist for the security team."),
];

/// The cases every entry point must satisfy.
pub const CASES: &[Case] = &[
    Case {
        name: "multi-word rollout",
        query: "quarzblau rollout checklist",
        expected: "mem-07",
        top_k: 3,
        vector_only: true,
    },
    Case {
        name: "german kaltstart",
        query: "Kaltstart Verhalten der Wärmepumpe",
        expected: "mem-12",
        top_k: 3,
        vector_only: false,
    },
    Case {
        name: "nginx upstream tuning",
        query: "nginx upstream timeout tuning",
        expected: "mem-19",
        top_k: 3,
        vector_only: false,
    },
    Case {
        name: "proper noun ADF-77",
        query: "ADF-77 certificate rotation window first Tuesday",
        expected: "mem-22",
        top_k: 3,
        vector_only: true,
    },
    Case {
        name: "diluted long target",
        query: "warehouse forklift battery charging schedule",
        expected: "mem-25",
        top_k: 3,
        vector_only: true,
    },
    Case {
        name: "postgres autovacuum",
        query: "postgres vacuum autovacuum threshold",
        expected: "mem-31",
        top_k: 3,
        vector_only: false,
    },
    Case {
        name: "berlin office move",
        query: "Berlin office move date",
        expected: "mem-34",
        top_k: 3,
        vector_only: false,
    },
    Case {
        name: "symvault token rotation",
        query: "symvault token rotation before quarterly audit",
        expected: "mem-38",
        top_k: 3,
        vector_only: true,
    },
];

/// The bank id a returned memory content belongs to.
#[must_use]
pub fn id_of(content: &str) -> Option<&'static str> {
    HAYSTACK
        .iter()
        .find(|(_, text)| *text == content)
        .map(|(name, _)| *name)
}
