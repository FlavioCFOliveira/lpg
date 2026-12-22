//! The memory of the built-in functions (rmp #415) and the durations'
//! arithmetic at its limits (rmp #421).

use rand::RngExt;

use super::{ArithOp, Builds, DayToSecond, Func, TABLE, call_in, temporal_arith};
use crate::catalog::TokenKind;
use crate::error::Error;
use crate::query::expr::Env;
use crate::test_support::lpg_test;
use crate::types::Value;

/// An environment that records what is charged.
#[derive(Default)]
struct Meter {
    held: u64,
    peak: u64,
}

impl Env for Meter {
    fn param(&self, _: usize) -> Value {
        unreachable!("no expression is evaluated")
    }
    fn property(&mut self, _: &Value, _: u64) -> Result<Value, Error> {
        unreachable!("no expression is evaluated")
    }
    fn tokens(&mut self, _: &Value) -> Result<Vec<u64>, Error> {
        unreachable!("no expression is evaluated")
    }
    fn exists(&mut self, _: usize, _: &[Value]) -> Result<bool, Error> {
        unreachable!("no expression is evaluated")
    }
    fn value_query(&mut self, _: usize, _: usize, _: &[Value]) -> Result<Value, Error> {
        unreachable!("no expression is evaluated")
    }
    fn now(&self) -> jiff::Timestamp {
        jiff::Timestamp::UNIX_EPOCH
    }
    fn principal(&self) -> &str {
        unreachable!("no expression is evaluated")
    }
    fn token(&self, _: TokenKind, _: &str) -> Option<u64> {
        unreachable!("no expression is evaluated")
    }
    fn charge(&mut self, bytes: u64) -> Result<(), Error> {
        self.held += bytes;
        self.peak = self.peak.max(self.held);
        Ok(())
    }
    fn uncharge(&mut self, bytes: u64) {
        self.held -= bytes;
    }
}

/// Large arguments for `f`, none for a function that takes none.
fn large(f: Func) -> Vec<Vec<Value>> {
    const N: usize = 50_000;
    let list = Value::List((0..N as i64).map(Value::Int).collect());
    let path = Value::Path((0..=2 * N as u64).collect());
    // One byte; two bytes whose upper case is two characters; three bytes
    // that decompose to 33 (U+FDFA), the largest growth there is.
    let texts = ["a", "\u{149}", "\u{fdfa}"].map(|c| Value::string(&c.repeat(N)));
    match f {
        Func::CharLength | Func::Upper | Func::Lower | Func::Trim | Func::Normalize(_) => {
            texts.into_iter().map(|t| vec![t]).collect()
        }
        Func::Left | Func::Right => texts
            .into_iter()
            .map(|t| vec![t, Value::Int(N as i64 - 1)])
            .collect(),
        Func::List => vec![vec![Value::Int(1); N]],
        Func::TrimList => vec![vec![list, Value::Int(1)]],
        Func::Cardinality | Func::Size => vec![vec![list]],
        Func::PathLength | Func::Elements => vec![vec![path]],
        Func::PathJoin => vec![
            std::iter::once(Value::Node(0))
                .chain((0..N as u64).flat_map(|i| [Value::Edge(2 * i + 1), Value::Node(2 * i + 2)]))
                .collect(),
        ],
        Func::EdgesDisjoint => {
            let edges = |from: u64| Value::List((from..from + N as u64).map(Value::Edge).collect());
            vec![vec![edges(0), edges(N as u64)]]
        }
        // No argument is large, or, for a path value, the caller charges
        // it: it reads the graph.
        _ => Vec::new(),
    }
}

/// rmp #415: every built-in function charges at least the memory it takes,
/// or takes next to none, whatever the size of its arguments. A function
/// added to the table with neither fails here.
#[test]
fn every_function_charges_what_it_builds() {
    for r in TABLE {
        let calls = large(r.func);
        assert!(
            !calls.is_empty() || matches!(r.builds, Builds::Fixed) || r.func == Func::PathValue,
            "{}: a result of any size needs a case here",
            r.name
        );
        for args in calls {
            let mut env = Meter::default();
            let mut out = None;
            let heap = allocation_counter::measure(|| {
                out = Some(call_in(r.func, &args, &mut env));
            });
            let v = out.unwrap().unwrap_or_else(|e| panic!("{}: {e}", r.name));
            assert!(
                heap.bytes_max <= env.peak + 1024,
                "{}: {} bytes allocated, {} charged",
                r.name,
                heap.bytes_max,
                env.peak
            );
            let kept = u64::try_from(heap.bytes_current).unwrap();
            assert!(
                kept <= env.held + 1024 && env.held <= kept + 1024,
                "{}: {kept} bytes kept, {} charged",
                r.name,
                env.held
            );
            drop(v);
        }
    }
}

/// `n` near a power of two or a limit of `i64`, or any.
fn near(rng: &mut impl RngExt) -> i64 {
    let d = rng.random_range(-3..=3);
    match rng.random_range(0..5) {
        0 => i64::MAX.wrapping_add(d),
        1 => i64::MIN.wrapping_sub(d),
        2 => (1i64 << rng.random_range(0..63)).wrapping_add(d),
        3 => -(1i64 << rng.random_range(0..63)) + d.max(0),
        _ => d,
    }
}

/// The duration of `s` seconds and `n` nanoseconds in `0..1e9`, or 22015
/// when `s` passes `i64`: the oracle's result.
fn exact(s: i128, n: i128) -> Result<Value, String> {
    let s = s + n.div_euclid(1_000_000_000);
    i64::try_from(s)
        .map(|seconds| {
            Value::DayToSecond(DayToSecond {
                seconds,
                nanos: n.rem_euclid(1_000_000_000) as u32,
            })
        })
        .map_err(|_| "22015".to_string())
}

lpg_test! {
    /// rmp #421: adding, subtracting, multiplying and dividing durations
    /// near the limits gives the exact result or 22015. The oracle keeps
    /// seconds and nanoseconds apart, so that nothing passes `i128`.
    fn duration_arithmetic_is_exact_or_overflows(ctx) {
        let rng = &mut ctx.stream("durations");
        let run = |op, a: &Value, b: &Value| {
            temporal_arith(op, a, b).map_err(|e| e.code().to_string())
        };
        for _ in 0..20_000 {
            let mut d = || DayToSecond {
                seconds: near(rng),
                nanos: match rng.random_range(0..3) {
                    0 => 0,
                    1 => 999_999_999,
                    _ => rng.random_range(0..1_000_000_000),
                },
            };
            let (x, y) = (d(), d());
            let k = near(rng);
            let (vx, vy, vk) = (Value::DayToSecond(x), Value::DayToSecond(y), Value::Int(k));
            let parts = |d: DayToSecond| (i128::from(d.seconds), i128::from(d.nanos));
            let ((xs, xn), (ys, yn), kk) = (parts(x), parts(y), i128::from(k));
            assert_eq!(run(ArithOp::Add, &vx, &vy), exact(xs + ys, xn + yn), "{x:?} + {y:?}");
            assert_eq!(run(ArithOp::Sub, &vx, &vy), exact(xs - ys, xn - yn), "{x:?} - {y:?}");
            let product = exact(xs * kk, xn * kk);
            assert_eq!(run(ArithOp::Mul, &vx, &vk), product, "{x:?} * {k}");
            assert_eq!(run(ArithOp::Mul, &vk, &vx), product, "{k} * {x:?}");
            let total = xs * 1_000_000_000 + xn;
            match run(ArithOp::Div, &vx, &vk) {
                Err(code) if k == 0 => assert_eq!(code, "22012"),
                Err(code) => {
                    // Only the least duration by -1 has no result.
                    assert_eq!(code, "22015", "{x:?} / {k}");
                    assert!(k == -1 && xs == i128::from(i64::MIN), "{x:?} / {k}");
                }
                Ok(Value::DayToSecond(q)) => {
                    let q = i128::from(q.seconds) * 1_000_000_000 + i128::from(q.nanos);
                    let rest = total - q * kk;
                    assert!(
                        rest.abs() < kk.abs() && rest.signum() * total.signum() >= 0,
                        "{x:?} / {k} = {q} ns"
                    );
                }
                Ok(other) => panic!("{x:?} / {k} = {other:?}"),
            }
        }
        // The reported case, in both orders.
        let d = Value::DayToSecond(DayToSecond { seconds: 1 << 62, nanos: 0 });
        let k = Value::Int(1 << 57);
        for (a, b) in [(&d, &k), (&k, &d)] {
            assert_eq!(run(ArithOp::Mul, a, b), Err("22015".to_string()));
        }
    }
}
