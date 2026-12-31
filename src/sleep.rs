use std::time::{Duration, Instant};

const PRESET_MINUTES: [u16; 5] = [15, 30, 45, 60, 90];
const FADE_SECONDS: f32 = 30.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepTick {
    None,
    /// Volume should be updated during the 30-second fade-out ramp.
    SetVolume(u8),
    /// Timer expired: stop playback and restore the saved original volume.
    Expired { restore_volume: u8 },
}

/// Sleep timer that steps through 15/30/45/60/90m -> Off and fades volume down
/// over the final 30 seconds before stopping playback and restoring volume.
#[derive(Debug, Default)]
pub struct SleepTimer {
    deadline: Option<Instant>,
    base_volume: Option<u8>,
    last_faded_volume: Option<u8>,
    preset_index: Option<usize>,
}

impl SleepTimer {
    pub fn set_minutes(&mut self, minutes: u16) {
        if minutes == 0 {
            self.cancel();
            return;
        }
        self.deadline = Some(Instant::now() + Duration::from_secs(minutes as u64 * 60));
        self.base_volume = None;
        self.last_faded_volume = None;
        self.preset_index = PRESET_MINUTES.iter().position(|&m| m == minutes);
    }

    /// Steps through 15 -> 30 -> 45 -> 60 -> 90 -> Off, returning the new minutes (if active).
    pub fn cycle(&mut self) -> Option<u16> {
        let next = match self.preset_index {
            None if self.deadline.is_some() => None, // custom --sleep turns off on press
            None => Some(0),
            Some(i) if i + 1 < PRESET_MINUTES.len() => Some(i + 1),
            Some(_) => None,
        };
        match next {
            Some(idx) => {
                let mins = PRESET_MINUTES[idx];
                self.set_minutes(mins);
                Some(mins)
            }
            None => {
                self.cancel();
                None
            }
        }
    }

    pub fn cancel(&mut self) -> Option<u8> {
        let restore = self.base_volume.take();
        self.deadline = None;
        self.last_faded_volume = None;
        self.preset_index = None;
        restore
    }

    pub fn is_fading(&self) -> bool {
        self.base_volume.is_some()
    }

    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        let deadline = self.deadline?;
        Some(deadline.saturating_duration_since(now))
    }

    pub fn label(&self, now: Instant) -> Option<String> {
        let rem = self.remaining(now)?;
        let secs = rem.as_secs();
        let mins = secs / 60;
        let rem_secs = secs % 60;
        Some(format!("{mins:02}:{rem_secs:02}"))
    }

    pub fn tick(&mut self, now: Instant, current_volume: u8) -> SleepTick {
        let Some(deadline) = self.deadline else {
            return SleepTick::None;
        };
        if now >= deadline {
            let restore = self.base_volume.take().unwrap_or(current_volume);
            self.deadline = None;
            self.last_faded_volume = None;
            self.preset_index = None;
            return SleepTick::Expired {
                restore_volume: restore,
            };
        }

        let rem_secs = deadline.saturating_duration_since(now).as_secs_f32();
        if rem_secs <= FADE_SECONDS {
            let base = *self.base_volume.get_or_insert(current_volume);
            let factor = (rem_secs / FADE_SECONDS).clamp(0.0, 1.0);
            let target = ((base as f32) * factor).round() as u8;
            if self.last_faded_volume != Some(target) {
                self.last_faded_volume = Some(target);
                return SleepTick::SetVolume(target);
            }
        }
        SleepTick::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycles_presets_and_fades_out() {
        let mut timer = SleepTimer::default();
        assert_eq!(timer.cycle(), Some(15));
        assert_eq!(timer.cycle(), Some(30));
        assert_eq!(timer.cycle(), Some(45));
        assert_eq!(timer.cycle(), Some(60));
        assert_eq!(timer.cycle(), Some(90));
        assert_eq!(timer.cycle(), None);

        let now = Instant::now();
        timer.deadline = Some(now + Duration::from_secs(15));
        assert_eq!(timer.tick(now, 80), SleepTick::SetVolume(40));
        assert!(timer.is_fading());
        assert_eq!(
            timer.tick(now + Duration::from_secs(16), 40),
            SleepTick::Expired { restore_volume: 80 }
        );
    }
}
