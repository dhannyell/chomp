//! Weather timecycles (`data/timecycle/w_*.xml`): every lighting, sky and
//! post-processing value of one weather at [`KEYFRAME_HOURS`].

use std::collections::HashMap;

/// Clock hours of the 13 keyframes. The files do not say; these place the
/// keyframes' own sky colours where Leonida's summer sun puts them (dawn
/// twilight at 6:00, sunrise at 7:00, sunset at 20:00, dusk at 21:00).
pub const KEYFRAME_HOURS: [f32; 13] = [0., 5., 6., 7., 10., 13., 16., 17., 18., 19., 20., 21., 22.];

/// One weather's keyframes for the island-wide (`GLOBAL`) region.
#[derive(Clone, Debug, Default)]
pub struct Cycle {
    pub name: String,
    values: HashMap<String, [f32; 13]>,
}

impl Cycle {
    /// Reads the `GLOBAL` region of a timecycle file.
    pub fn parse(text: &str) -> Option<Self> {
        let name = text
            .split_once("<cycle name=\"")
            .and_then(|(_, rest)| rest.split_once('"'))
            .map(|(name, _)| name.to_string())?;
        let (_, region) = text.split_once("<region name=\"GLOBAL\">")?;
        let region = region.split_once("</region>").map_or(region, |(r, _)| r);
        // Weather-wide values (`cloud_cover`, `Fog`...) hold one number for every hour.
        let high_level = text
            .split_once("<High_Level_Vars>")
            .and_then(|(_, rest)| rest.split_once("</High_Level_Vars>"))
            .map_or("", |(vars, _)| vars);
        let mut values = HashMap::new();
        for line in high_level.lines().chain(region.lines()) {
            let Some((tag, rest)) = line.trim().strip_prefix('<').and_then(|l| l.split_once('>')) else {
                continue;
            };
            let Some((body, _)) = rest.split_once("</") else { continue };
            let numbers: Vec<f32> = body.split_whitespace().filter_map(|v| v.parse().ok()).collect();
            let keys = match numbers.len() {
                13 => numbers.try_into().unwrap(),
                1 => [numbers[0]; 13],
                _ => continue,
            };
            values.insert(tag.to_ascii_lowercase(), keys);
        }
        (!values.is_empty()).then_some(Self { name, values })
    }

    /// `name` at clock `hour`, linear between keyframes and from 22:00 back
    /// round to midnight.
    pub fn sample(&self, name: &str, hour: f32) -> Option<f32> {
        let keys = self.values.get(name)?;
        let hour = hour.rem_euclid(24.);
        let next = KEYFRAME_HOURS.iter().position(|&h| h > hour).unwrap_or(13);
        let prev = next.checked_sub(1).unwrap_or(12);
        let (h0, h1) = (KEYFRAME_HOURS[prev], if next == 13 { 24. } else { KEYFRAME_HOURS[next] });
        let t = ((hour - h0) / (h1 - h0)).clamp(0., 1.);
        Some(keys[prev] + (keys[next % 13] - keys[prev]) * t)
    }

    /// `name` at `hour`, or `default` when the file lacks it.
    pub fn get(&self, name: &str, hour: f32, default: f32) -> f32 {
        self.sample(name, hour).unwrap_or(default)
    }

    pub fn rgb(&self, prefix: &str, hour: f32, default: f32) -> [f32; 3] {
        ["r", "g", "b"].map(|c| self.get(&format!("{prefix}_{c}"), hour, default))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_between_keyframes_and_across_midnight() {
        let text = "<High_Level_Vars>\n<cloud_cover> 0.7</cloud_cover>\n</High_Level_Vars>\n\
            <cycle name=\"Test\" regions=\"1\">\n<region name=\"GLOBAL\">\n\
            <a> 0 5 6 7 10 13 16 17 18 19 20 21 22</a>\n<b> 2.5</b>\n</region>\n\
            <region name=\"URBAN\">\n<a> 9 9 9 9 9 9 9 9 9 9 9 9 9</a>\n</region>";
        let cycle = Cycle::parse(text).unwrap();
        assert_eq!(cycle.name, "Test");
        assert_eq!(cycle.sample("a", 13.), Some(13.));
        assert_eq!(cycle.sample("a", 8.5), Some(8.5));
        assert_eq!(cycle.sample("a", 23.), Some(11.));
        assert_eq!(cycle.sample("b", 3.), Some(2.5));
        assert_eq!(cycle.sample("c", 3.), None);
        assert_eq!(cycle.sample("cloud_cover", 3.), Some(0.7));
    }
}
