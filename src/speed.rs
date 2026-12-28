//! Velocidad de una copia y tiempo que le falta.

use crate::{entry, tr, trn};
use std::collections::VecDeque;

const SECOND: i64 = 1_000_000;
/// Se promedia lo último: ni da saltos ni tarda en notar que el disco se ha atascado.
const WINDOW: i64 = 5 * SECOND;

#[derive(Default)]
pub struct Speed {
    /// (microsegundos, bytes copiados hasta entonces)
    samples: VecDeque<(i64, u64)>,
}

impl Speed {
    pub fn add(&mut self, now: i64, done: u64) {
        self.samples.push_back((now, done));
        while self.samples.get(1).is_some_and(|(at, _)| now - at >= WINDOW) {
            self.samples.pop_front();
        }
    }

    /// Bytes por segundo, o `None` mientras no haya pasado lo suficiente para saberlo.
    fn rate(&self) -> Option<u64> {
        let (first, last) = (self.samples.front()?, self.samples.back()?);
        let elapsed = last.0 - first.0;
        let copied = last.1.saturating_sub(first.1);
        (elapsed >= SECOND).then_some((copied as f64 * SECOND as f64 / elapsed as f64) as u64)
    }

    /// «35 MB/s · quedan unos 2 min», con `left` bytes por copiar.
    pub fn describe(&self, left: u64) -> String {
        let Some(rate) = self.rate() else { return tr!("Calculando…").into() };
        let speed = tr!("{size}/s", size = entry::human_size(rate));
        // Parado, el tiempo restante sería infinito.
        if rate == 0 { speed } else { format!("{speed}  ·  {}", remaining(left.div_ceil(rate))) }
    }
}

/// Redondeado hacia arriba y sin más precisión de la que se puede prometer.
fn remaining(seconds: u64) -> String {
    let minutes = seconds.div_ceil(60);
    match seconds {
        0..=5 => tr!("quedan unos segundos").into(),
        6..=55 => tr!("quedan unos {n} s", n = seconds.next_multiple_of(5)),
        _ if minutes < 60 => trn!("queda {n} min aprox.", "quedan unos {n} min", minutes as usize),
        _ => tr!("quedan unas {h} h {m} min", h = minutes / 60, m = minutes % 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_latest_pace() {
        let mut speed = Speed::default();
        speed.add(0, 0);
        assert_eq!(speed.rate(), None);
        for second in 1..=10 {
            speed.add(second * SECOND, second as u64 * 1000);
        }
        assert_eq!(speed.rate(), Some(1000));
        // Se atasca: a los cinco segundos ya no se cuenta lo de antes.
        for second in 11..=15 {
            speed.add(second * SECOND, 10_000);
        }
        assert_eq!(speed.rate(), Some(0));
        assert_eq!(speed.describe(500), "0 B/s");
    }

    #[test]
    fn remaining_time() {
        assert_eq!(remaining(0), "quedan unos segundos");
        assert_eq!(remaining(12), "quedan unos 15 s");
        assert_eq!(remaining(56), "queda 1 min aprox.");
        assert_eq!(remaining(61), "quedan unos 2 min");
        assert_eq!(remaining(3541), "quedan unas 1 h 0 min");
        assert_eq!(remaining(2 * 3600 + 60), "quedan unas 2 h 1 min");
    }
}
