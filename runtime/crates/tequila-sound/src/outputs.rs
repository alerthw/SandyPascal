//! The outputs a menu offers. Windows takes some milliseconds to list them, which a thread that draws a menu does not have: it gets those of the last
//! look, and another look is on its way if that was a while ago.
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::choice::Output;
use crate::{endpoint, guard, lock};

struct Looked {
    outputs: Vec<Output>,
    at: Option<Instant>,
    looking: bool,
}

static LOOKED: Mutex<Looked> = Mutex::new(Looked { outputs: Vec::new(), at: None, looking: false });
/// A look is as good as new for so long.
const FRESH: Duration = Duration::from_secs(2);

/// The outputs there were at the last look; none before the first one is done.
pub fn outputs() -> Vec<Output> {
    let mut looked = lock(&LOOKED);
    if !looked.looking && looked.at.is_none_or(|at| at.elapsed() >= FRESH) {
        looked.looking = std::thread::Builder::new().name("sound: list of outputs".into()).spawn(look).is_ok();
    }
    looked.outputs.clone()
}

fn look() {
    let outputs = guard(Vec::new(), endpoint::listed);
    let mut looked = lock(&LOOKED);
    *looked = Looked { outputs, at: Some(Instant::now()), looking: false };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_asks_does_not_wait_and_has_them_soon() {
        let begun = Instant::now();
        outputs();
        assert!(begun.elapsed() < Duration::from_millis(500), "{:?}", begun.elapsed());
        assert!(crate::crew::soon(|| lock(&LOOKED).at.is_some()));
        // (A PC may have none.)
        assert!(outputs().iter().all(|output| output.id.starts_with('{')));
    }
}
