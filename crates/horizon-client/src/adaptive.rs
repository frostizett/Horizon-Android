//! Single-owner feedback for the 3D target. HUD, input coordinates and the
//! Android swapchain stay at the same resolution across scale changes.
#[derive(Default)]
pub struct Controller {
    target: u32,
    ceiling: u32,
    scale: u32,
    time: f32,
    count: u32,
    cpu: f32,
    gpu: f32,
    samples: u32,
    streak: i32,
}
impl Controller {
    fn reset_window(&mut self) {
        self.time = 0.;
        self.count = 0;
        self.cpu = 0.;
        self.gpu = 0.;
        self.samples = 0;
    }

    /// Returns the effective world resolution percentage. Frame intervals
    /// include pacing, processor timings exclude the deliberate sleep.
    pub fn update(
        &mut self,
        target: u32,
        ceiling: u32,
        frame: f32,
        cpu: f32,
        gpu: Option<f32>,
    ) -> u32 {
        let ceiling = ceiling.clamp(25, 100);
        if self.target != target || self.ceiling != ceiling {
            *self = Self {
                target,
                ceiling,
                scale: ceiling,
                ..Self::default()
            };
        }
        if !matches!(target, 30 | 60 | 90) || !(0.1..=150.).contains(&frame) || !cpu.is_finite() {
            self.reset_window();
            self.streak = 0;
            return self.scale;
        }
        self.time += frame;
        self.count += 1;
        self.cpu += cpu;
        if let Some(ms) = gpu.filter(|v| v.is_finite() && *v > 0.) {
            self.gpu += ms;
            self.samples += 1;
        }
        if self.time < 550. {
            return self.scale;
        }
        let budget = 1000. / target as f32;
        let dt = self.time / self.count as f32;
        let cpu = self.cpu / self.count as f32;
        let gpu = self.gpu / self.samples.max(1) as f32;
        let gpu_known = self.samples * 4 >= self.count;
        let cpu_bound = gpu_known && cpu > budget && gpu < 0.75 * budget;
        if !cpu_bound && (dt > budget * 1.08 || gpu > budget * 1.02) {
            self.streak = self.streak.min(0) - 1;
        } else if dt < budget * 1.045 && cpu.max(gpu) < budget * 0.77 {
            self.streak = self.streak.max(0) + 1;
        } else {
            self.streak = 0;
        }
        if self.streak <= -2 {
            self.scale = self.scale.saturating_sub(5).max(50.min(ceiling));
            self.streak = 0;
        } else if self.streak >= 5 {
            self.scale = (self.scale + 5).min(ceiling);
            self.streak = 0;
        }
        self.reset_window();
        self.scale
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_slow_recovery_and_stalls() {
        for target in [30, 60, 90] {
            let mut c = Controller::default();
            let dt = 1000. / target as f32;
            for _ in 0..1200 {
                c.update(target, 85, dt * 1.25, 5., None);
            }
            assert_eq!(c.scale, 50);
            for _ in 0..30 {
                c.update(target, 85, dt, 3., None);
            }
            assert_eq!(c.scale, 50);
            for _ in 0..2400 {
                c.update(target, 85, dt, 3., None);
            }
            assert_eq!(c.scale, 85);
            for _ in 0..100 {
                c.update(target, 85, 200., 5., None);
            }
            assert_eq!(c.scale, 85);
            assert_eq!(c.update(target, 25, dt, 8., None), 25);
        }
    }

    #[test]
    fn cpu_bound_and_pacing_do_not_degrade_image() {
        let mut c = Controller::default();
        for _ in 0..500 {
            c.update(90, 100, 19., 18., Some(5.));
        }
        assert_eq!(c.scale, 100);
        for _ in 0..500 {
            c.update(60, 100, 16.8, 8., Some(10.));
        }
        assert_eq!(c.scale, 100);
        for _ in 0..96 {
            c.update(90, 100, 16.8, 5., Some(16.));
        }
        assert_eq!(c.scale, 95);
        assert_eq!(c.update(0, 100, 18., 6., None), 100);
    }
}
