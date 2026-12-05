//! The game's sky model: Bruneton's precomputed atmosphere (Rayleigh and Mie
//! scattering with an ozone layer) with the timecycle's `sky_new_*` values,
//! integrated once per frame on the CPU for the few directions the renderer
//! needs.

use glam::Vec3;

/// Physical atmosphere, lengths in km, coefficients per km.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Atmosphere {
    pub planet_radius: f32,
    pub top_radius: f32,
    pub rayleigh: Vec3,
    pub rayleigh_height: f32,
    pub mie_scattering: Vec3,
    pub mie_absorption: Vec3,
    pub mie_height: f32,
    pub mie_g: f32,
    pub ozone: Vec3,
}

impl Default for Atmosphere {
    /// Bruneton's Earth, which the game's values reproduce.
    fn default() -> Self {
        Self {
            planet_radius: 6360.,
            top_radius: 6460.,
            rayleigh: Vec3::new(5.802e-3, 13.558e-3, 33.1e-3),
            rayleigh_height: 8.,
            mie_scattering: Vec3::splat(3.996e-3),
            mie_absorption: Vec3::splat(0.444e-3),
            mie_height: 1.2,
            mie_g: 0.8,
            ozone: Vec3::new(0.650e-3, 1.881e-3, 0.085e-3),
        }
    }
}

/// What a light of unit illuminance does through the atmosphere, seen from
/// the ground.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkyLight {
    /// Fraction of the light reaching the ground.
    pub transmittance: Vec3,
    /// Sky radiance straight up.
    pub zenith: Vec3,
    /// Sky radiance at the horizon, a quarter turn from the light.
    pub horizon: Vec3,
    /// Mean sky radiance over the upper hemisphere, cosine weighted.
    pub average: Vec3,
}

impl Atmosphere {
    fn extinction(&self, height: f32) -> Vec3 {
        let rayleigh = (-height.max(0.) / self.rayleigh_height).exp();
        let mie = (-height.max(0.) / self.mie_height).exp();
        // Bruneton's tent-shaped ozone layer peaking at 25 km.
        let ozone = if height < 25. { height / 15. - 2. / 3. } else { -height / 15. + 8. / 3. }.max(0.);
        self.rayleigh * rayleigh + (self.mie_scattering + self.mie_absorption) * mie + self.ozone * ozone
    }

    /// Distance from `origin` (relative to the planet centre) along `dir` to
    /// the top of the atmosphere, or None when the planet is in the way.
    fn to_top(&self, origin: Vec3, dir: Vec3) -> Option<f32> {
        let b = origin.dot(dir);
        let c = origin.length_squared();
        let ground = b * b - c + self.planet_radius * self.planet_radius;
        if b < 0. && ground > 0. && -b - ground.sqrt() > 0. {
            return None;
        }
        let top = b * b - c + self.top_radius * self.top_radius;
        (top > 0.).then(|| -b + top.sqrt())
    }

    fn optical_depth(&self, origin: Vec3, dir: Vec3, steps: usize) -> Option<Vec3> {
        let length = self.to_top(origin, dir)?;
        let step = length / steps as f32;
        Some((0..steps).fold(Vec3::ZERO, |sum, i| {
            let p = origin + dir * (step * (i as f32 + 0.5));
            sum + self.extinction(p.length() - self.planet_radius) * step
        }))
    }

    /// Single-scattered radiance along `view` from the ground for a light of
    /// unit illuminance from `light`.
    fn scattered(&self, view: Vec3, light: Vec3) -> Vec3 {
        const STEPS: usize = 24;
        let origin = Vec3::new(0., 0., self.planet_radius + 0.002);
        let Some(length) = self.to_top(origin, view) else { return Vec3::ZERO };
        let length = length.min(300.);
        let mu = view.dot(light);
        let rayleigh_phase = 3. / (16. * std::f32::consts::PI) * (1. + mu * mu);
        let g = self.mie_g;
        let mie_phase = 3. / (8. * std::f32::consts::PI) * ((1. - g * g) * (1. + mu * mu))
            / ((2. + g * g) * (1. + g * g - 2. * g * mu).max(1e-4).powf(1.5));
        let step = length / STEPS as f32;
        let mut depth = Vec3::ZERO;
        let mut sum = Vec3::ZERO;
        for i in 0..STEPS {
            let p = origin + view * (step * (i as f32 + 0.5));
            let height = p.length() - self.planet_radius;
            let extinction = self.extinction(height);
            depth += extinction * step * 0.5;
            if let Some(to_light) = self.optical_depth(p, light, 12) {
                let through = (-(depth + to_light)).exp();
                let rayleigh = self.rayleigh * (-height / self.rayleigh_height).exp() * rayleigh_phase;
                let mie = self.mie_scattering * (-height / self.mie_height).exp() * mie_phase;
                sum += through * (rayleigh + mie) * step;
            }
            depth += extinction * step * 0.5;
        }
        sum
    }

    /// The sky lit by a light from `light` (Z up), single scattering plus a
    /// share `multiple` for the light scattered more than once.
    pub fn sky(&self, light: Vec3, multiple: f32) -> SkyLight {
        let light = light.normalize();
        let origin = Vec3::new(0., 0., self.planet_radius + 0.002);
        let transmittance = self.optical_depth(origin, light, 32).map_or(Vec3::ZERO, |d| (-d).exp());
        let side = Vec3::new(-light.y, light.x, 0.).try_normalize().unwrap_or(Vec3::X);
        // A little above the true horizon, where buildings meet the sky.
        let horizon_dir = (side + Vec3::Z * 0.1).normalize();
        let radiance = |dir: Vec3| self.scattered(dir, light);
        // Cosine-weighted mean from a few rings of the upper hemisphere.
        let mut average = Vec3::ZERO;
        let mut weight = 0.;
        for elevation in [0.08f32, 0.35, 0.75, 1.25] {
            for k in 0..6 {
                let azimuth = k as f32 * std::f32::consts::TAU / 6.;
                let dir = Vec3::new(azimuth.cos() * elevation.cos(), azimuth.sin() * elevation.cos(), elevation.sin());
                let w = elevation.sin() * elevation.cos();
                average += radiance(dir) * w;
                weight += w;
            }
        }
        // Light scattered more than once arrives from everywhere about evenly,
        // with the blue of the whole sky: share `multiple` of the mean.
        let average = average / weight;
        let isotropic = average * multiple * 4.;
        SkyLight {
            transmittance,
            zenith: radiance(Vec3::Z) + isotropic,
            horizon: radiance(horizon_dir) + isotropic,
            average: average + isotropic,
        }
    }
}

/// Direction to the sun (X east, Y north, Z up) at a local clock `hour` on
/// day `day` of the year, at `latitude` and `longitude` in degrees, in a time
/// zone `utc_offset` hours from UTC.
pub fn sun_direction(hour: f32, day: f32, latitude: f32, longitude: f32, utc_offset: f32) -> Vec3 {
    let declination = (-23.44f32).to_radians() * (std::f32::consts::TAU / 365. * (day + 10.)).cos();
    let solar_hour = hour - utc_offset + longitude / 15. - 12.;
    let angle = (solar_hour * 15.).to_radians();
    let lat = latitude.to_radians();
    let east = -declination.cos() * angle.sin();
    let north = declination.sin() * lat.cos() - declination.cos() * lat.sin() * angle.cos();
    let up = declination.sin() * lat.sin() + declination.cos() * lat.cos() * angle.cos();
    Vec3::new(east, north, up).normalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noon_sky_is_blue_and_sunset_light_red() {
        let air = Atmosphere::default();
        let noon = air.sky(Vec3::new(0., 0.3, 1.), 0.);
        assert!(noon.zenith.z > noon.zenith.x * 2.);
        assert!(noon.transmittance.x > 0.8);
        let sunset = air.sky(Vec3::new(1., 0., 0.03), 0.);
        assert!(sunset.transmittance.x > sunset.transmittance.z * 4.);
        assert_eq!(air.sky(Vec3::new(1., 0., -0.3), 0.).transmittance, Vec3::ZERO);
    }

    #[test]
    fn sun_rises_in_the_east_and_peaks_near_solar_noon() {
        let at = |hour| sun_direction(hour, 172., 25.8, -80.2, -4.);
        assert!(at(7.).x > 0.9 && at(7.).z > 0. && at(6.).z < 0.);
        assert!(at(13.3).z > 0.98);
        assert!(at(20.).x < -0.9 && at(20.).z > 0. && at(20.6).z < 0.);
    }
}
