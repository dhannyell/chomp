//! Outdoor light from the game's weather timecycles: the sun's place for the
//! clock, the sky through the game's own atmosphere, and the exposure the
//! game's auto-exposure settles on.

use super::*;
use chomp_render::{Lighting, WaterLight};
use glam::Vec3;
use chomp_render::atmosphere::{Atmosphere, sun_direction};
use chomp_vfs::timecycle::Cycle;
use super::game_data::{TextFiles, elements};

/// Clock hour of each time-of-day preset: Noon, Morning, Golden, Dusk.
pub(super) const PRESET_HOURS: [f32; 4] = [13., 9., 19., 20.];

/// Weather of each weather preset (Clear, Cloudy, Overcast), as the weather
/// file names them.
pub(super) const PRESET_WEATHERS: [&str; 3] = ["sunny", "clouds", "overcast"];

/// One of the game's weathers and its timecycle.
#[derive(Debug)]
pub(super) struct Weather {
    /// As the weather file writes it.
    pub name: String,
    pub cycle: Cycle,
    /// The light last asked for, kept while the clock stands still.
    last: std::sync::Mutex<Option<(f32, Lighting)>>,
}

impl Weather {
    pub fn new(name: String, cycle: Cycle) -> Self {
        Self { name, cycle, last: Default::default() }
    }

    /// Outdoor light at a clock hour.
    pub fn lighting(&self, hour: f32) -> Lighting {
        let mut last = self.last.lock().unwrap();
        if let Some((at, light)) = *last
            && at == hour
        {
            return light;
        }
        let light = timecycle_lighting(&self.cycle, hour);
        *last = Some((hour, light));
        light
    }

    /// The name for people: `CLOUDSCAPE_MIXED_HEAVY` as "Cloudscape mixed heavy".
    pub fn label(&self) -> String {
        let words = self.name.replace('_', " ").to_lowercase();
        let mut chars = words.chars();
        chars.next().map_or(String::new(), |c| c.to_uppercase().chain(chars).collect())
    }

    /// The renderer's own cloud preset (clear, cloudy, overcast) nearest
    /// this weather's cloud cover.
    pub fn cloud_preset(&self, hour: f32) -> u8 {
        (self.cycle.get("cloud_cover", hour, 0.).clamp(0., 1.) * 2.).round() as u8
    }
}

/// The weather named `name` (any case).
pub(super) fn weather<'a>(weathers: &'a [Weather], name: &str) -> Option<&'a Weather> {
    weathers.iter().find(|w| w.name.eq_ignore_ascii_case(name))
}

/// Leonida's south-east coast in late June, on summer time. The game data
/// does not give its place on Earth.
const LATITUDE: f32 = 25.8;
const LONGITUDE: f32 = -80.2;
const UTC_OFFSET: f32 = -4.;
const DAY_OF_YEAR: f32 = 172.;

/// The game's weathers in the weather file's order, each with its
/// timecycle (and none when `CHOMP_TIMECYCLE` is `0`). The weather file
/// (`CContentsOfWeatherXmlFile`) lists the timecycle files and which cycle
/// each weather uses; without one, every timecycle file is a weather of its
/// own cycle's name.
pub(super) fn load_weathers(text: &TextFiles) -> Vec<Weather> {
    if std::env::var("CHOMP_TIMECYCLE").is_ok_and(|v| v == "0") {
        return Vec::new();
    }
    let Some((_, file)) = text.with_root("CContentsOfWeatherXmlFile").next() else {
        return text
            .with_root("timecycle_keyframe_data")
            .filter_map(|(_, xml)| Cycle::parse(xml))
            .map(|cycle| Weather::new(cycle.name.clone(), cycle))
            .collect();
    };
    let section = |name: &str| {
        file.split_once(&format!("<{name}>"))
            .and_then(|(_, rest)| rest.split_once(&format!("</{name}>")))
            .map_or("", |(body, _)| body)
    };
    let cycles: HashMap<String, Cycle> = elements(section("WeatherTimeCycleFileNames"), "Item")
        .into_iter()
        .filter_map(|path| Cycle::parse(text.resolve(path)?))
        .map(|c| (c.name.to_ascii_lowercase(), c))
        .collect();
    // Each weather type names itself first and its cycle further on.
    section("WeatherTypeDatas")
        .split("</TimeCycleName>")
        .filter_map(|item| {
            let name = elements(item, "Name").into_iter().next()?;
            let cycle = item.rsplit_once("<TimeCycleName>")?.1.trim();
            Some(Weather::new(name.to_string(), cycles.get(&cycle.to_ascii_lowercase())?.clone()))
        })
        .collect()
}

/// The game's luminance for this sky's radiance. Taken as 1/π: with it the
/// clear noon sky lands under the game's lowest exposure (-11 EV) and on
/// the colours of an in-game capture; at the full scale it overshoots the
/// clamp by 1.5 EV and washes out.
const GAME_UNITS: f32 = 1. / std::f32::consts::PI;

fn luminance(c: Vec3) -> f32 {
    c.dot(Vec3::new(0.2126, 0.7152, 0.0722))
}

/// The atmosphere of a timecycle's `sky_new_*` values. Their colours are
/// Bruneton's coefficients over a common scale.
fn atmosphere(c: &Cycle, hour: f32) -> Atmosphere {
    let g = |name: &str, default| c.get(name, hour, default);
    let rgb = |name: &str, default| Vec3::from(c.rgb(name, hour, default));
    let aerosol = g("sky_scattering_aerosol_density_scale", 1.);
    let planet_radius = g("sky_new_planet_radius", 6360.);
    Atmosphere {
        planet_radius,
        top_radius: planet_radius + g("sky_new_karman_line", 100.),
        rayleigh: rgb("sky_new_ray_scattering_col", 0.) * 36.25e-3 * g("sky_new_ray_scattering_intensity", 1.),
        rayleigh_height: g("sky_new_ray_density_scale", 8.),
        mie_scattering: rgb("sky_new_mie_scattering_col", 0.) * 6.93e-3 * g("sky_new_mie_scattering_intensity", 1.) * aerosol,
        mie_absorption: rgb("sky_new_mie_absorption_col", 0.) * 0.77e-3 * g("sky_new_mie_absorption_intensity", 1.) * aerosol,
        mie_height: g("sky_new_mie_density_scale", 1.2),
        mie_g: g("sky_new_mie_phase_eccentricity", 0.8),
        ozone: rgb("sky_new_ozo_extinction_col", 0.) * 1.994e-3 * g("sky_new_ozo_extinction_intensity", 1.),
    }
}

/// Display-ready outdoor light for a weather at a clock hour.
pub(super) fn timecycle_lighting(c: &Cycle, hour: f32) -> Lighting {
    let g = |name: &str, default| c.get(name, hour, default);
    let rgb = |name: &str, default| Vec3::from(c.rgb(name, hour, default));
    let air = atmosphere(c, hour);
    let multiple = g("sky_new_multiscattering_extra_boost", 0.3);
    let sun = sun_direction(hour, DAY_OF_YEAR, LATITUDE, LONGITUDE, UTC_OFFSET);
    // The moon stands roughly opposite the sun.
    let moon = Vec3::new(-sun.x, -sun.y, (-sun.z).max(0.25)).normalize();
    let sun_sky = air.sky(sun, multiple);
    let moon_sky = air.sky(moon, multiple);

    let sun_lux = g("sky_scattering_sun_illuminance", 99968.);
    let moon_lux = g("sky_scattering_moon_illuminance", 1.);
    let sky_tint = rgb("sky_scattering_sky_col", 1.) * g("sky_new_intensity_sky", 1.);
    let sky_sun = rgb("sky_scattering_sun_col", 1.) * sun_lux * g("sky_scattering_sun_intensity_multiplier", 1.);
    let sky_moon = rgb("sky_scattering_moon_col", 1.) * moon_lux * g("sky_scattering_moon_intensity_multiplier", 1.);
    // The atmosphere is cloudless; heavy cloud cover greys the sky it hides,
    // while sparse fair-weather clouds leave the clear sky between them blue.
    let cover = g("cloud_cover", 0.).clamp(0., 1.);
    let overcast_desat = ((cover - 0.45) / 0.55).clamp(0., 1.);
    let sky = |of_sun: Vec3, of_moon: Vec3| {
        let clear = (of_sun * sky_sun + of_moon * sky_moon) * sky_tint;
        clear.lerp(Vec3::splat(luminance(clear)), overcast_desat)
    };
    let zenith = sky(sun_sky.zenith, moon_sky.zenith);
    let horizon = sky(sun_sky.horizon, moon_sky.horizon);
    let ambient = sky(sun_sky.average, moon_sky.average);

    // The directional light follows the sun by day and the moon by night.
    let light_colour = rgb("light_dir_col", 1.) * g("light_dir_mult", 1.);
    let by_day = sun.z > 0.;
    // On average clouds hide this share of the directional light.
    let clouded = 1. - (g("cloud_cover", 0.) * g("local_atmosphere_cloud_shadow_alpha", 0.)).clamp(0., 1.);
    let light_colour = light_colour * clouded;
    let (direction, direct) = if by_day {
        (sun, light_colour * sun_lux * sun_sky.transmittance * g("light_dir_sun_mult", 1.))
    } else {
        (moon, light_colour * moon_lux * moon_sky.transmittance * g("light_dir_moon_mult", 1.))
    };

    // Auto-exposure (PS_CalculateExposure) meters the screen: grey surfaces
    // facing every way (walls catch a low sun that roofs miss) and the sky
    // above them. Its exposure in EV is log2(key / luminance), positive in
    // the dark, shifted by the compensation curve the timecycle draws over
    // that same EV, and clamped.
    // The timecycle's `sky_scattering_irradiance_scale` (typically ~1.75)
    // accounts for RTGI/bent-normal sky occlusion on scene surfaces; without
    // ray-traced sky visibility, halving it keeps shadows deep and prevents
    // ambient fill from outshining the sky dome itself.
    let ambient = ambient * (g("sky_scattering_irradiance_scale", 1.) * 0.50);
    let facing = 0.5 + 0.5 * direction.z.max(0.);
    // The game averages the log of the screen's luminance, so the shade and
    // the sky weigh in as much as the sunlit surfaces.
    let lit = 0.18 * (luminance(direct) * facing / std::f32::consts::PI + luminance(ambient));
    let shade = 0.18 * luminance(ambient);
    let sky = luminance((zenith + horizon) * 0.5);
    let scene = (0.3 * lit.max(1e-6).log2() + 0.3 * shade.max(1e-6).log2() + 0.4 * sky.max(1e-6).log2()).exp2();
    let scene = scene * GAME_UNITS;
    let metered = (g("postfx_exposure_key_value", 0.18) / scene).log2();
    let ev = (metered + compensation(c, hour, metered) + g("postfx_exposure", 0.) + g("postfx_exposure_tweak", 0.))
        .clamp(g("postfx_exposure_min", -11.), g("postfx_exposure_max", 32.));
    let exposure = ev.exp2() * GAME_UNITS;

    Lighting {
        direction: direction.to_array(),
        // The renderer's diffuse term leaves out Lambert's 1/π.
        direct: (direct * exposure / std::f32::consts::PI).to_array(),
        zenith: (zenith * exposure).to_array(),
        horizon: (horizon * exposure).to_array(),
        ambient: (ambient * exposure).to_array(),
        filmic: filmic(c, hour, ev.exp2()),
        water: water_light(c, hour),
        cloud_cover: cover,
        fog: [
            g("local_atmosphere_fog_density", 0.).max(0.),
            g("local_atmosphere_fog_height", 100.),
            g("local_atmosphere_fog_falloff", 500.).max(1.),
        ],
    }
}

/// The timecycle's sea water at an hour.
fn water_light(c: &Cycle, hour: f32) -> WaterLight {
    let rgb = |name: &str| {
        let scale = c.get(&format!("{name}_scale"), hour, 1.);
        ["r", "g", "b"].map(|ch| c.get(&format!("{name}_{ch}"), hour, 1.) * scale)
    };
    WaterLight {
        extinction: rgb("water_clip_extinction"),
        scattering: rgb("water_clip_scattering"),
        phase: ["r", "g", "b"].map(|ch| c.get(&format!("water_clip_phase_{ch}"), hour, 0.).clamp(-0.99, 0.99)),
        reflection: c.get("water_reflection_color_mult", hour, 0.5),
        fog_opacity: [
            c.get("water_surface_fog_opacity_multiplier", hour, 1.),
            c.get("water_surface_fog_opacity_offset", hour, 0.),
        ],
    }
}

/// The exposure compensation in EV for an exposure of `ev`: the timecycle's
/// Hermite curve through its control points with tangents, or its older
/// power curve when it has none.
fn compensation(c: &Cycle, hour: f32, ev: f32) -> f32 {
    let g = |name: &str, default| c.get(name, hour, default);
    let points: Vec<[f32; 4]> = (0..8)
        .map_while(|i| {
            let p = |field: &str| c.sample(&format!("postfx_exposure_compensation_ev_cp{i}_{field}"), hour);
            Some([p("x")?, p("y")?, p("tan_in")?, p("tan_out")?])
        })
        .collect();
    if let (Some(first), Some(last)) = (points.first(), points.last()) {
        if ev <= first[0] {
            return first[1];
        }
        if ev >= last[0] {
            return last[1];
        }
        for pair in points.windows(2) {
            let ([x0, y0, _, out], [x1, y1, into, _]) = (pair[0], pair[1]);
            if ev <= x1 && x1 > x0 {
                let h = x1 - x0;
                let t = (ev - x0) / h;
                let (t2, t3) = (t * t, t * t * t);
                return (2. * t3 - 3. * t2 + 1.) * y0
                    + (t3 - 2. * t2 + t) * h * out
                    + (-2. * t3 + 3. * t2) * y1
                    + (t3 - t2) * h * into;
            }
        }
    }
    let (input_min, input_max) = (g("postfx_exposure_compensation_input_ev_min", -14.), g("postfx_exposure_compensation_input_ev_max", 10.));
    let t = ((ev - input_min) / (input_max - input_min)).clamp(0., 1.).powf(g("postfx_exposure_compensation_curve_exp", 0.25));
    let (ev_min, ev_max) = (g("postfx_exposure_compensation_ev_min", 4.), g("postfx_exposure_compensation_ev_max", -4.));
    ev_min + (ev_max - ev_min) * t
}

/// The filmic curve for an exposure multiplier: the timecycle's dark curve
/// at or above 2^`filmic_exposure_dark`, its bright one at or below
/// 2^`filmic_exposure_bright`, blended between (PS_CalculateExposure).
fn filmic(c: &Cycle, hour: f32, exposure: f32) -> [f32; 7] {
    let g = |name: &str, default| c.get(name, hour, default);
    let (dark, bright) = (g("postfx_tonemap_filmic_exposure_dark", 1.).exp2(), g("postfx_tonemap_filmic_exposure_bright", -2.).exp2());
    let t = if (bright - dark).abs() > 1e-6 { ((exposure - dark) / (bright - dark)).clamp(0., 1.) } else { 0. };
    let defaults = [0.22, 0.3, 0.1, 0.2, 0.01, 0.3, 4.];
    ["a", "b", "c", "d", "e", "f", "w"].iter().zip(defaults).map(|(k, d)| {
        let low = g(&format!("postfx_tonemap_filmic_{k}"), d);
        low + (g(&format!("postfx_tonemap_filmic_{k}_bright"), low) - low) * t
    }).collect::<Vec<_>>().try_into().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timecycle_lighting_follows_the_clock() {
        let keys = |v: [f32; 13]| v.map(|x| format!("{x}")).join(" ");
        let text = format!(
            "<cycle name=\"T\" regions=\"1\">\n<region name=\"GLOBAL\">\n\
             <sky_new_ray_scattering_col_r> 0.1598</sky_new_ray_scattering_col_r>\n\
             <sky_new_ray_scattering_col_g> 0.3738</sky_new_ray_scattering_col_g>\n\
             <sky_new_ray_scattering_col_b> 0.9131</sky_new_ray_scattering_col_b>\n\
             <sky_new_mie_scattering_col_r> 0.5767</sky_new_mie_scattering_col_r>\n\
             <sky_new_mie_scattering_col_g> 0.5767</sky_new_mie_scattering_col_g>\n\
             <sky_new_mie_scattering_col_b> 0.5767</sky_new_mie_scattering_col_b>\n\
             <sky_scattering_sun_intensity_multiplier> {}</sky_scattering_sun_intensity_multiplier>\n\
             </region>",
            keys([0., 0., 0.5, 1., 1., 1., 1., 1., 0.5, 1., 0.5, 0.5, 0.])
        );
        let cycle = Cycle::parse(&text).unwrap();
        let noon = timecycle_lighting(&cycle, 13.);
        let golden = timecycle_lighting(&cycle, 19.);
        assert!(noon.direction[2] > 0.95 && golden.direction[2] > 0. && golden.direction[0] < -0.8);
        // A grey card in the clear noon sun reaches the filmic curve's middle,
        // under its white point.
        let lum = |c: [f32; 3]| luminance(Vec3::from(c));
        assert!((0.4..1.5).contains(&(0.18 * lum(noon.direct))), "{noon:?}");
        assert!(noon.zenith[2] > noon.zenith[0] && golden.direct[0] > golden.direct[2] * 1.5, "{golden:?}");
    }
}

