// Real elapsed seconds across a local day (23/24/25 hours in many zones).
pub const MIN_BLOCK_DP: i32 = 24;
pub const HOUR_DP: i32 = 48;
pub const MAX_LANES: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    pub idx: usize,
    pub y_dp: i32,
    pub height_dp: i32,
    pub lane: usize,
    pub lanes: usize,
}

pub fn blocks(day_start: i64, day_end: i64, ranges: &[(i64, i64)]) -> Vec<Placement> {
    let height = scale(day_end - day_start);
    let mut input: Vec<_> = ranges
        .iter()
        .enumerate()
        .filter_map(|(idx, &(s, e))| {
            let start = s.max(day_start);
            let end = e.min(day_end);
            if end <= start {
                return None;
            }
            let y = scale(start - day_start).min(height.saturating_sub(MIN_BLOCK_DP));
            let h = MIN_BLOCK_DP.max(scale(end - day_start) - y).min(height - y);
            Some((idx, y, h))
        })
        .collect();
    input.sort_by_key(|&(idx, y, _)| (y, idx));

    let mut result = Vec::with_capacity(input.len());
    let mut occupied_until = Vec::<i32>::new();
    let mut group_start = 0;
    let mut group_end = 0;

    for (idx, y_dp, height_dp) in input {
        if y_dp >= group_end {
            finish_group(&mut result[group_start..], occupied_until.len());
            occupied_until.clear();
            group_start = result.len();
            group_end = y_dp;
        }
        let end = y_dp + height_dp;
        let lane = if let Some(lane) = occupied_until.iter().position(|&until| until <= y_dp) {
            occupied_until[lane] = end;
            lane
        } else {
            let lane = occupied_until.len();
            occupied_until.push(end);
            lane
        };
        group_end = group_end.max(end);
        result.push(Placement {
            idx,
            y_dp,
            height_dp,
            lane,
            lanes: 1,
        });
    }
    finish_group(&mut result[group_start..], occupied_until.len());
    result
}

fn finish_group(group: &mut [Placement], count: usize) {
    for slot in group {
        slot.lanes = count.min(MAX_LANES);
    }
}

pub fn scale(seconds: i64) -> i32 {
    ((seconds.max(0) * i64::from(HOUR_DP) + 1799) / 3600).min(i32::MAX as i64) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_uses_scale_and_nearby_short_blocks_get_nonoverlapping_lanes() {
        let slots = blocks(
            0,
            3600 * 24,
            &[
                (3600, 3600 + 2700),
                (3600 + 300, 3600 + 600),
                (3 * 3600, 4 * 3600),
            ],
        );
        assert_eq!(
            (
                slots[0].y_dp,
                slots[0].height_dp,
                slots[0].lane,
                slots[0].lanes
            ),
            (48, 36, 0, 2)
        );
        assert_eq!(
            (
                slots[1].y_dp,
                slots[1].height_dp,
                slots[1].lane,
                slots[1].lanes
            ),
            (52, 24, 1, 2)
        );
        assert_eq!((slots[2].lane, slots[2].lanes), (0, 1));
    }

    #[test]
    fn clips_day_edges_and_limits_drawing_lanes_without_dropping_data() {
        let end = 3600 * 23;
        let ranges = [
            (-1800, 3600),
            (0, 3600),
            (0, 3600),
            (0, 3600),
            (end - 60, end + 3600),
            (end, end + 300),
        ];
        let slots = blocks(0, end, &ranges);
        assert_eq!(slots.len(), 5);
        assert_eq!(slots[0].y_dp, 0);
        assert_eq!(slots[0].lanes, MAX_LANES);
        assert_eq!(slots[3].lane, 3);
        let last = &slots[4];
        assert_eq!(last.y_dp + last.height_dp, HOUR_DP * 23);
    }
}
