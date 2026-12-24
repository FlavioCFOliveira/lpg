//! The control tasks (TS-30 Benchmark framework, Tasks; rmp #114):
//! `NewRound`, `ClearStats`, `ResetInputs`, `SetProp`, `Wait`.
//!
//! Ported from Apache Lucene `lucene/benchmark/src/java/org/apache/lucene/
//! benchmark/byTask/tasks/NewRoundTask.java`, `ClearStatsTask.java`,
//! `ResetInputsTask.java`, `SetPropTask.java` and `WaitTask.java` @
//! `3d903e3` (Apache-2.0, Copyright The Apache Software Foundation).
//! `NewRound`, `ClearStats` and `ResetInputs` record no statistics, as in
//! Lucene. Each counts **0 records**, as Lucene's tasks return 0
//! (coordinator DECISION on rmp #114).

use std::time::Duration;

use crate::task::{PerfTask, Registry, TaskCtx, TaskError, TaskSpec, no_params};

#[derive(Clone)]
struct NewRound;

impl PerfTask for NewRound {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        let line = ctx.run.config_mut().new_round();
        ctx.run.log(&format!("\n{line}\n"));
        Ok(0)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }

    fn should_not_record_stats(&self) -> bool {
        true
    }
}

#[derive(Clone)]
struct ClearStats;

impl PerfTask for ClearStats {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        ctx.run.points().clear();
        Ok(0)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }

    fn should_not_record_stats(&self) -> bool {
        true
    }
}

#[derive(Clone)]
struct ResetInputs;

impl PerfTask for ResetInputs {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        ctx.run.reset_inputs();
        Ok(0)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }

    fn should_not_record_stats(&self) -> bool {
        true
    }

    fn resets_inputs(&self) -> bool {
        true
    }
}

#[derive(Clone)]
struct SetProp {
    name: String,
    value: String,
}

impl PerfTask for SetProp {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        ctx.run
            .config_mut()
            .set(&self.name, &self.value)
            .map_err(|e| TaskError::Fatal(format!("SetProp: {e}")))?;
        Ok(0)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

#[derive(Clone)]
struct Wait {
    duration: Duration,
}

impl PerfTask for Wait {
    fn do_logic(&mut self, ctx: &mut TaskCtx<'_>) -> Result<u64, TaskError> {
        // Sleeps in slices so that `stop_now` ends a background `Wait`.
        let end = std::time::Instant::now() + self.duration;
        loop {
            let now = std::time::Instant::now();
            if now >= end || ctx.stop_requested() {
                break;
            }
            std::thread::sleep((end - now).min(Duration::from_millis(10)));
        }
        Ok(0)
    }

    fn clone_task(&self) -> Box<dyn PerfTask> {
        Box::new(self.clone())
    }
}

/// Parses `Wait`'s parameter: a number of seconds with an optional unit
/// `s`, `m` or `h` (Lucene `WaitTask.setParams`).
///
/// # Errors
///
/// A missing or malformed time.
pub fn parse_wait(params: Option<&str>) -> Result<Duration, String> {
    let p = params
        .ok_or("you must specify the wait time, e.g. Wait(10.0s), Wait(4.5m), Wait(2h)")?
        .trim();
    let (num, mult) = if let Some(n) = p.strip_suffix('s') {
        (n, 1.0)
    } else if let Some(n) = p.strip_suffix('m') {
        (n, 60.0)
    } else if let Some(n) = p.strip_suffix('h') {
        (n, 3600.0)
    } else {
        (p, 1.0)
    };
    let secs: f64 = num
        .trim()
        .parse()
        .map_err(|e| format!("wait time {p:?}: {e}"))?;
    Duration::try_from_secs_f64(secs * mult).map_err(|e| format!("wait time {p:?}: {e}"))
}

/// Parses `SetProp(name, value)`: the text before the first comma is the
/// name, the rest the value, both trimmed (Lucene `SetPropTask.setParams`).
///
/// # Errors
///
/// No comma or an empty name.
pub fn parse_set_prop(params: Option<&str>) -> Result<(String, String), String> {
    let p = params.ok_or("SetProp needs (name, value)")?;
    let (n, v) = p.split_once(',').ok_or("SetProp needs (name, value)")?;
    let (n, v) = (n.trim(), v.trim());
    if n.is_empty() {
        return Err("SetProp: an empty property name".to_owned());
    }
    Ok((n.to_owned(), v.to_owned()))
}

/// Registers the control tasks.
pub fn register(r: &mut Registry) {
    r.register("NewRound", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(NewRound) as Box<dyn PerfTask>)
    });
    r.register("ClearStats", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(ClearStats) as Box<dyn PerfTask>)
    });
    r.register("ResetInputs", |s: &TaskSpec| {
        no_params(s)?;
        Ok(Box::new(ResetInputs) as Box<dyn PerfTask>)
    });
    r.register("SetProp", |s: &TaskSpec| {
        let (name, value) = parse_set_prop(s.params.as_deref())?;
        Ok(Box::new(SetProp { name, value }) as Box<dyn PerfTask>)
    });
    r.register("Wait", |s: &TaskSpec| {
        let duration = parse_wait(s.params.as_deref())?;
        Ok(Box::new(Wait { duration }) as Box<dyn PerfTask>)
    });
}
