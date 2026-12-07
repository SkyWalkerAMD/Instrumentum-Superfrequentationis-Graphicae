//! Offline reference workflow for the observed power/temperature editor (discovery 07).
//! These controls use the editor's integer percentages, temperature and priority. Hardware
//! submissions on Linux use the independently verified transaction API in this crate.

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct Controls {
    pub power_pct: i32,
    pub temp_c: i32,
    pub temp_priority: bool,
}

/// An out-of-range source or an unobserved zero-length lower branch has no known mapped value.
pub fn linked_value(source: [i32; 3], destination: [i32; 3], value: i32) -> Option<i32> {
    let [low, middle, high] = source;
    let [to_low, to_middle, to_high] = destination;
    if !(low <= middle && middle <= high && to_low <= to_middle && to_middle <= to_high)
        || !(low..=high).contains(&value)
    {
        return None;
    }
    if value == middle {
        return (low != middle).then_some(to_middle);
    }
    let (end, target) = if value > middle {
        (high, to_high)
    } else {
        (low, to_low)
    };
    let fraction = (f64::from(value) - f64::from(middle)) / (f64::from(end) - f64::from(middle));
    let change = (fraction * (f64::from(target) - f64::from(to_middle))).trunc();
    Some((f64::from(to_middle) + change).clamp(f64::from(to_low), f64::from(to_high)) as i32)
}

pub trait EditorDriver {
    fn set_power(&mut self, percent: i32) -> bool;
    fn power(&mut self) -> Option<i32>;
    fn set_thermal(&mut self, degrees: i32, priority: bool) -> bool;
    fn thermal(&mut self) -> Option<(i32, bool)>;
}

pub enum EditorAction {
    Apply(Controls),
    Reset { cached_defaults: Controls },
}

pub fn submit(
    driver: &mut impl EditorDriver,
    mut snapshot: Controls,
    action: EditorAction,
    force: bool,
) -> Controls {
    let target = match action {
        EditorAction::Apply(draft) => draft,
        EditorAction::Reset { cached_defaults } => cached_defaults,
    };
    if force || target.power_pct != snapshot.power_pct {
        driver.set_power(target.power_pct);
        snapshot.power_pct = driver.power().unwrap_or_default();
    }
    if force || (target.temp_c, target.temp_priority) != (snapshot.temp_c, snapshot.temp_priority) {
        driver.set_thermal(target.temp_c, target.temp_priority);
        (snapshot.temp_c, snapshot.temp_priority) = driver.thermal().unwrap_or_default();
    }
    snapshot
}
