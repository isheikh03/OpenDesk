//! Keep the picture current on a slow link. Frames a slow network can't carry would
//! otherwise queue up, leaving the viewer seconds behind; holding back means the next
//! frame is captured fresh when the network has room for it.
//!
//! The viewer confirms the frames it shows, and a confirmation covers everything
//! older. That gives the delivery rate, and data in flight is limited to what that
//! rate can deliver in slightly more than the path's baseline latency. The margin
//! lets the rate keep growing whenever the link has more to give.
//!
//! The baseline can't be read off normal frames, which may have waited in a queue we
//! caused. So every so often the queue is allowed to drain and one frame is timed by
//! itself, an idea borrowed from BBR's RTT probing.

use std::collections::VecDeque;
use std::time::Duration;

/// Added to the latency target, so short paths have room to grow too.
const TARGET_MARGIN: Duration = Duration::from_millis(150);
const BASELINE_FACTOR: f64 = 1.5;
/// How much history the delivery rate is measured over.
const RATE_WINDOW: Duration = Duration::from_secs(1);
/// Don't trust a rate measured over less than this.
const MIN_RATE_SPAN: Duration = Duration::from_millis(100);
/// How often to re-measure the baseline, costing a brief pause in frames.
const PROBE_INTERVAL: Duration = Duration::from_secs(10);
/// Unconfirmed frames remembered, at most.
const MAX_TRACKED_FRAMES: usize = 256;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Probe {
    /// Normal running. Probe once this time is reached.
    #[default]
    Idle,
    /// Waiting for everything in flight to be confirmed.
    Draining,
    /// One frame is being timed, or is about to be.
    Timing,
}

#[derive(Debug, Default)]
pub struct FlowControl {
    /// Sent but unconfirmed: capture stamp and size.
    in_flight: VecDeque<(u64, u64)>,
    in_flight_bytes: u64,
    /// When data was confirmed, and how much.
    delivered: VecDeque<(u64, u64)>,
    /// Lowest latency seen since the last probe, or that probe's result.
    baseline_us: Option<u64>,
    probe: Probe,
    next_probe_us: u64,
}

impl FlowControl {
    pub fn on_sent(&mut self, capture_us: u64, bytes: u64) {
        self.in_flight.push_back((capture_us, bytes));
        self.in_flight_bytes += bytes;
        if self.in_flight.len() > MAX_TRACKED_FRAMES {
            if let Some((_, old)) = self.in_flight.pop_front() {
                self.in_flight_bytes -= old;
            }
        }
    }

    /// The viewer has shown the frame stamped `capture_us`.
    pub fn on_confirmed(&mut self, capture_us: u64, now_us: u64) {
        let mut bytes = 0;
        let mut newest = None;
        while let Some(&(stamp, size)) = self.in_flight.front() {
            if stamp > capture_us {
                break;
            }
            self.in_flight.pop_front();
            self.in_flight_bytes -= size;
            bytes += size;
            newest = Some(stamp);
        }
        let Some(newest) = newest else {
            return;
        };
        let latency = now_us.saturating_sub(newest);
        self.delivered.push_back((now_us, bytes));

        if self.probe == Probe::Timing && self.in_flight.is_empty() {
            // Sending the frame took time too, which isn't part of the path's baseline.
            let rate = self.delivery_rate(now_us).unwrap_or(f64::INFINITY);
            let sending_us = (bytes as f64 / rate * 1e6) as u64;
            self.baseline_us = Some(latency.saturating_sub(sending_us));
            self.probe = Probe::Idle;
            self.next_probe_us = now_us + PROBE_INTERVAL.as_micros() as u64;
        } else {
            self.baseline_us = Some(self.baseline_us.map_or(latency, |b| b.min(latency)));
        }
    }

    /// Bytes per second confirmed recently, if there's enough history to say.
    fn delivery_rate(&mut self, now_us: u64) -> Option<f64> {
        let window = RATE_WINDOW.as_micros() as u64;
        while self
            .delivered
            .front()
            .is_some_and(|&(when, _)| now_us.saturating_sub(when) > window)
        {
            self.delivered.pop_front();
        }
        let &(first, _) = self.delivered.front()?;
        // Only what arrived after the first sample counts towards the span it spans.
        let bytes: u64 = self.delivered.iter().skip(1).map(|&(_, b)| b).sum();
        let span = Duration::from_micros(now_us.saturating_sub(first));
        (span >= MIN_RATE_SPAN && bytes > 0).then(|| bytes as f64 / span.as_secs_f64())
    }

    /// Should the next frame wait? Never when nothing is in flight, so a sender can
    /// always make progress, however large a frame is.
    pub fn should_hold_back(&mut self, now_us: u64) -> bool {
        if self.in_flight.is_empty() {
            if self.probe == Probe::Draining {
                self.probe = Probe::Timing;
            }
            return false;
        }
        let Some(rate) = self.delivery_rate(now_us) else {
            // No measurements yet. Hold back only if the oldest frame is well overdue.
            let oldest = self.in_flight.front().map_or(now_us, |&(stamp, _)| stamp);
            return now_us.saturating_sub(oldest) >= 2 * TARGET_MARGIN.as_micros() as u64;
        };
        if self.probe == Probe::Idle && now_us >= self.next_probe_us {
            self.probe = Probe::Draining;
        }
        if self.probe != Probe::Idle {
            return true;
        }
        let baseline = self.baseline_us.unwrap_or(0) as f64 / 1e6;
        let target = baseline * BASELINE_FACTOR + TARGET_MARGIN.as_secs_f64();
        self.in_flight_bytes as f64 >= rate * target
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1000;

    /// A link with a bandwidth and a fixed delay, carrying a sender that wants
    /// `frame_bytes` every `frame_interval_ms`. Returns the sender's fps and the
    /// latency of the last frames delivered.
    fn simulate(
        bytes_per_sec: f64,
        delay_ms: u64,
        frame_bytes: u64,
        frame_interval_ms: u64,
    ) -> (f64, f64) {
        // Real streams open with a keyframe many times the size of later frames.
        let keyframe_bytes = frame_bytes * 8;
        let mut flow = FlowControl::default();
        let mut link_free_at = 0u64;
        let mut arrivals: VecDeque<(u64, u64)> = VecDeque::new(); // arrival, stamp
        let mut next_frame = 0u64;
        let mut sent = 0u32;
        let mut latency = 0u64;
        let total_ms = 21_000;
        for now in (0..total_ms * MS).step_by(MS as usize) {
            while arrivals.front().is_some_and(|&(when, _)| when <= now) {
                let (_, stamp) = arrivals.pop_front().unwrap();
                latency = now - stamp;
                flow.on_confirmed(stamp, now);
            }
            if now >= next_frame && !flow.should_hold_back(now) {
                let bytes = if sent == 0 {
                    keyframe_bytes
                } else {
                    frame_bytes
                };
                flow.on_sent(now, bytes);
                let transmit = (bytes as f64 / bytes_per_sec * 1e6) as u64;
                link_free_at = link_free_at.max(now) + transmit;
                arrivals.push_back((link_free_at + delay_ms * MS, now));
                sent += 1;
                next_frame = now + frame_interval_ms * MS;
            }
        }
        (
            f64::from(sent) / (total_ms as f64 / 1000.0),
            latency as f64 / 1000.0,
        )
    }

    #[test]
    fn a_fast_link_is_not_throttled() {
        // 100 MB/s, 10 ms: a 90 KB frame every 33 ms fits with room to spare.
        let (fps, latency) = simulate(100e6, 10, 90_000, 33);
        assert!(fps > 28.0, "{fps}");
        assert!(latency < 20.0, "{latency}");
    }

    #[test]
    fn a_long_fast_path_is_not_throttled() {
        // 300 ms each way must not hold a fast link to one frame per round trip.
        let (fps, latency) = simulate(100e6, 300, 90_000, 33);
        assert!(fps > 25.0, "{fps}");
        assert!(latency < 350.0, "{latency}");
    }

    #[test]
    fn a_slow_link_keeps_latency_low_by_dropping_the_frame_rate() {
        // 625 KB/s (5 Mbit/s) can carry about 7 of these frames per second, of 30.
        let (fps, latency) = simulate(625_000.0, 25, 90_000, 33);
        assert!((5.0..9.0).contains(&fps), "{fps}");
        assert!(latency < 450.0, "{latency}");
    }

    #[test]
    fn probing_measures_the_baseline_without_the_queue() {
        let mut flow = FlowControl::default();
        // Establish a delivery rate, with the queue inflating latency to 800 ms.
        for i in 0..5 {
            flow.on_sent(i * 100 * MS, 10_000);
            flow.on_confirmed(i * 100 * MS, (i * 100 + 800) * MS);
        }
        assert_eq!(flow.baseline_us, Some(800 * MS));

        let now = 1300 * MS;
        flow.on_sent(now, 1000);
        // Time to probe: hold back until what's in flight has drained.
        assert!(flow.should_hold_back(now));
        assert_eq!(flow.probe, Probe::Draining);
        flow.on_confirmed(now, now + 500 * MS);
        assert!(!flow.should_hold_back(now + 500 * MS));
        assert_eq!(flow.probe, Probe::Timing);

        // One frame alone, then nothing more until it's confirmed.
        let sent = now + 500 * MS;
        flow.on_sent(sent, 1000);
        assert!(flow.should_hold_back(sent + 10 * MS));
        flow.on_confirmed(sent, sent + 60 * MS);
        assert_eq!(flow.probe, Probe::Idle);
        assert!(
            flow.baseline_us.unwrap() <= 60 * MS,
            "{:?}",
            flow.baseline_us
        );
        assert!(flow.next_probe_us > sent);
    }

    #[test]
    fn a_frame_larger_than_the_window_still_gets_sent() {
        let mut flow = FlowControl::default();
        assert!(!flow.should_hold_back(0));
        flow.on_sent(0, 10_000_000);
        flow.on_confirmed(0, 50 * MS);
        assert!(!flow.should_hold_back(60 * MS));
    }

    #[test]
    fn it_holds_back_while_an_early_frame_is_overdue() {
        let mut flow = FlowControl::default();
        flow.on_sent(0, 1000);
        assert!(!flow.should_hold_back(100 * MS));
        assert!(flow.should_hold_back(500 * MS));
    }

    #[test]
    fn a_confirmation_covers_everything_older() {
        let mut flow = FlowControl::default();
        flow.on_sent(10, 100);
        flow.on_sent(20, 200);
        flow.on_sent(30, 400);
        flow.on_confirmed(20, 1000);
        assert_eq!(flow.in_flight_bytes, 400);
        assert_eq!(flow.in_flight.len(), 1);
    }

    #[test]
    fn stale_and_bogus_confirmations_change_nothing() {
        let mut flow = FlowControl::default();
        flow.on_sent(100, 500);
        flow.on_confirmed(50, 1000);
        assert_eq!(flow.in_flight_bytes, 500);
        assert_eq!(flow.baseline_us, None);
    }

    #[test]
    fn tracking_is_bounded_when_confirmations_stop() {
        let mut flow = FlowControl::default();
        for i in 0..1000 {
            flow.on_sent(i, 10);
        }
        assert_eq!(flow.in_flight.len(), MAX_TRACKED_FRAMES);
        assert_eq!(flow.in_flight_bytes, 10 * MAX_TRACKED_FRAMES as u64);
    }
}
