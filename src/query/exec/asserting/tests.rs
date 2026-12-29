//! Tests of `AssertingOperator` (rmp #102).

use super::*;
use crate::query::exec::spill_tests::state;
use crate::query::exec::tests::support::rows;
use crate::sync::atomic::Ordering;
use crate::tx::Isolation;
use crate::tx::tests::db;
use crate::types::Value;

/// A test double operator: returns `batches` in order, then `None`; on
/// `reset` starts again, returning `after_reset` instead when given.
struct Double {
    batches: Vec<Batch>,
    after_reset: Option<Vec<Batch>>,
    pos: usize,
    resets: usize,
}

impl Operator for Double {
    fn next_batch(&mut self, _: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
        let list = match (&self.after_reset, self.resets) {
            (Some(other), r) if r > 0 => other,
            _ => &self.batches,
        };
        let b = list.get(self.pos).cloned();
        self.pos += 1;
        Ok(b)
    }

    fn reset(&mut self) {
        self.pos = 0;
        self.resets += 1;
    }

    fn take_inputs(&mut self, _: &mut Vec<Box<dyn Operator>>) {}
}

fn batch(width: usize, rows: &[i64]) -> Batch {
    let mut b = Batch::new(width);
    for &r in rows {
        b.push_owned(vec![Value::Int(r); width]);
    }
    b
}

/// A plan node of the kind `Distinct`, for the operator's name.
fn node() -> Node {
    Node::new(Op::Distinct(Vec::new()), Vec::new(), 0.0)
}

/// Pulls `op` to the end, `runs` times with a `reset` between, and
/// returns its panic message if it panicked.
fn pull(op: Double, runs: usize, width: usize) -> Option<String> {
    let (_d, e) = db();
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut st = state(None);
    st.width = width;
    let mut a = AssertingOperator::new(Box::new(op), &node());
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut cx = Cx {
            tx: &mut tx,
            st: &mut st,
        };
        for run in 0..runs {
            if run > 0 {
                a.reset();
            }
            while a.next_batch(&mut cx).unwrap().is_some() {}
        }
    }))
    .err()
    .map(|p| crate::test_support::lifecycle::payload_text(&*p))
}

fn double(batches: Vec<Batch>, after_reset: Option<Vec<Batch>>) -> Double {
    Double {
        batches,
        after_reset,
        pos: 0,
        resets: 0,
    }
}

/// A test double that returns an empty batch, a batch of the wrong width,
/// or other rows after a `reset` on the same argument row fails with a
/// message naming the operator and the rule; a correct double passes,
/// also when it returns its rows in another order after the reset.
#[test]
fn a_double_breaking_the_operator_contract_fails_with_a_named_message() {
    let m = pull(double(vec![batch(1, &[1]), Batch::new(1)], None), 1, 1).unwrap();
    assert!(
        m.contains(
            "AssertingOperator: Distinct returned an empty batch; a returned batch is never empty"
        ),
        "{m}"
    );
    let m = pull(double(vec![batch(2, &[1])], None), 1, 1).unwrap();
    assert!(
        m.contains("returned rows of 2 slots; the statement's frame has 1"),
        "{m}"
    );
    let m = pull(
        double(vec![batch(1, &[1, 2])], Some(vec![batch(1, &[1, 3])])),
        2,
        1,
    )
    .unwrap();
    assert!(
        m.contains(
            "AssertingOperator: Distinct returned other rows after reset on the same argument row"
        ),
        "{m}"
    );
    let m = pull(
        double(vec![batch(1, &[1, 2])], Some(vec![batch(1, &[1])])),
        2,
        1,
    )
    .unwrap();
    assert!(m.contains("2 rows") && m.contains("1 rows"), "{m}");
    assert_eq!(
        pull(double(vec![batch(1, &[1, 2]), batch(1, &[3])], None), 3, 1),
        None
    );
    assert_eq!(
        pull(
            double(
                vec![batch(1, &[1, 2])],
                Some(vec![batch(1, &[2]), batch(1, &[1])])
            ),
            2,
            1
        ),
        None
    );
}

/// Statements wrap each operator in an `AssertingOperator` while the
/// engine's switch is on, which it is by default, and not when it is off;
/// a statement whose `OPTIONAL MATCH` resets its right side once per row
/// passes the checks.
#[test]
fn statements_wrap_their_operators_while_the_switch_is_on() {
    let (_d, e) = db();
    assert!(e.core().asserting_ops.load(Ordering::Relaxed));
    rows(&e, "INSERT (:A {v: 1}), (:A {v: 2})-[:R]->(:B {v: 3})");
    let before = made();
    let r = rows(
        &e,
        "MATCH (a:A) OPTIONAL MATCH (a)-[:R]->(b:B) RETURN a.v AS a, b.v AS b ORDER BY a",
    );
    assert_eq!(
        r,
        vec![
            vec![Value::Int(1), Value::Null],
            vec![Value::Int(2), Value::Int(3)]
        ]
    );
    assert!(made() > before, "no operator was wrapped");
    e.core().asserting_ops.store(false, Ordering::Relaxed);
    let before = made();
    rows(&e, "MATCH (a:A) RETURN a.v AS v");
    assert_eq!(made(), before);
}

/// An operator that fails is not called again before a reset (rmp #523): a
/// consumer that went on would lose the error.
#[test]
fn a_call_after_an_error_fails_until_a_reset() {
    struct Fails;
    impl Operator for Fails {
        fn next_batch(&mut self, _: &mut Cx<'_>) -> Result<Option<Batch>, Error> {
            Err(crate::query::expr::internal("a failure"))
        }

        fn reset(&mut self) {}

        fn take_inputs(&mut self, _: &mut Vec<Box<dyn Operator>>) {}
    }
    let (_d, e) = db();
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut st = state(None);
    let mut cx = Cx {
        tx: &mut tx,
        st: &mut st,
    };
    let mut a = AssertingOperator::new(Box::new(Fails), &node());
    assert!(a.next_batch(&mut cx).is_err());
    a.reset();
    assert!(a.next_batch(&mut cx).is_err());
    let again = std::panic::AssertUnwindSafe(|| a.next_batch(&mut cx).is_err());
    let m = std::panic::catch_unwind(again).unwrap_err();
    let m = crate::test_support::lifecycle::payload_text(&*m);
    assert!(m.contains("was called again after an error"), "{m}");
}
