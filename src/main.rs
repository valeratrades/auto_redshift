use std::{
	ffi::OsStr,
	process::{Command, Output},
	sync::Arc,
};

use clap::Parser;
use config::{Commands, LiveSettings, SuspendAction, SuspendArgs, Waketime};
use jiff::Zoned;
use tracing::info;
use v_utils::Timeframe;

pub mod config;
mod debug;

#[derive(Clone, Debug, PartialEq)]
pub enum DaySection {
	Morning,
	Day,
	Evening,
	Night,
}

impl std::fmt::Display for DaySection {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			DaySection::Morning => write!(f, "morning"),
			DaySection::Day => write!(f, "day"),
			DaySection::Evening => write!(f, "evening"),
			DaySection::Night => write!(f, "night"),
		}
	}
}

/// Result of evaluating time against waketime
#[derive(Clone, Debug, PartialEq)]
pub struct TimeEvaluation {
	pub now_shifted: i32,
	pub day_section: DaySection,
	pub redshift: f32,
}

/// Actual display settings calculated from redshift value and config ranges
#[derive(Clone, Debug, PartialEq)]
pub struct DisplaySettings {
	pub temperature: f32,
	pub brightness: f32,
}

/// Calculate actual display settings from redshift value and config ranges
pub fn calculate_display_settings(redshift: f32, steps: u32, brightness_range: (f32, f32), temperature_range: (usize, usize)) -> DisplaySettings {
	assert!(steps > 0, "steps must be positive");
	let brightness_step = (brightness_range.1 - brightness_range.0) / steps as f32;
	let temperature_step = (temperature_range.1 - temperature_range.0) as f32 / steps as f32;

	let temperature = temperature_range.1 as f32 - redshift * temperature_step;
	let brightness = brightness_range.1 - redshift * brightness_step;

	DisplaySettings { temperature, brightness }
}

/// Pure function to evaluate time. Takes current hour/minute and waketime, returns evaluation result.
pub fn evaluate_time(current_hour: u32, current_minute: u32, waketime: &Waketime, redshift_duration: Timeframe, steps: u32) -> TimeEvaluation {
	let nm = current_hour * 60 + current_minute;
	let wt = waketime.hours * 60 + waketime.minutes;

	let mut now_shifted = nm as i32 - wt as i32;
	if now_shifted < 0 {
		now_shifted += 24 * 60;
	}

	let day_section = match now_shifted {
		t if (t > 20 * 60) || (t <= 150) => DaySection::Morning,
		t if t <= 150 + 8 * 60 => DaySection::Day,
		t if t <= 16 * 60 => DaySection::Evening,
		_ => DaySection::Night,
	};

	let max_redshift = steps as f32;
	let redshift = match &day_section {
		DaySection::Morning => 0.,
		DaySection::Day => 0.,
		DaySection::Evening =>
			if now_shifted > 12 * 60 {
				let until_full = std::time::Duration::from_secs((16 * 60 - now_shifted) as u64 * 60);
				(max_redshift * (1.0 - until_full.div_duration_f32(redshift_duration.duration()))).max(0.)
			} else {
				0.
			},
		DaySection::Night => max_redshift,
	};

	TimeEvaluation { now_shifted, day_section, redshift }
}
fn main() {
	v_utils::clientside!();

	let cli = config::Cli::parse();
	let settings = LiveSettings::new(cli.settings_flags, std::time::Duration::from_secs(60)).unwrap();
	let settings = Arc::new(settings);

	match cli.command {
		Commands::Start { waketime } => start(settings, waketime),
		Commands::Dbg { redshift } => debug::set_redshift(&settings.config().unwrap(), redshift),
		Commands::Lapse(args) => debug::lapse(&settings.config().unwrap(), args),
		Commands::Suspend(SuspendArgs {
			action: Some(SuspendAction::Lift), ..
		}) => lift_suspend(),
		Commands::Suspend(SuspendArgs { duration, action: None }) => suspend(duration, settings.config().unwrap().suspend_rollback),
	}
}

fn suspend(duration: Option<Timeframe>, rollback: Timeframe) {
	match duration {
		Some(tf) => {
			let until = jiff::Timestamp::now().checked_add(tf.duration()).expect("suspend duration within jiff's range");
			std::fs::write(v_utils::xdg_state_file!("suspended_until"), until.to_string()).unwrap();
		}
		None => std::fs::write(v_utils::xdg_runtime_file!("suspended"), "").unwrap(), // runtime dir is tmpfs, so reboot lifts it
	}

	let record = match std::fs::read_to_string(v_utils::xdg_runtime_file!("last_apply")) {
		Ok(s) => s,
		Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
		Err(e) => panic!("reading last apply: {e}"),
	};
	let mut fields = record.split_whitespace();
	let at: jiff::Timestamp = fields.next().expect("written by `set_redshift`").parse().expect("written by `set_redshift`");
	if at.checked_add(rollback.duration()).expect("rollback within jiff's range") < jiff::Timestamp::now() {
		return;
	}
	let previous: Vec<f32> = fields.map(|f| f.parse().expect("written by `set_redshift`")).collect();
	let [temperature, brightness] = previous[..] else {
		panic!("display settings at {at} were applied over unknown ones, nothing to roll back to");
	};
	info!(temperature, brightness, %at, "rolling back last apply");
	apply_display_settings(&DisplaySettings { temperature, brightness });
}

fn lift_suspend() {
	for lock in [v_utils::xdg_runtime_file!("suspended"), v_utils::xdg_state_file!("suspended_until")] {
		match std::fs::remove_file(&lock) {
			Err(e) if e.kind() != std::io::ErrorKind::NotFound => panic!("removing {}: {e}", lock.display()),
			_ => {}
		}
	}
}

fn suspended() -> bool {
	if v_utils::xdg_runtime_file!("suspended").exists() {
		return true;
	}
	match std::fs::read_to_string(v_utils::xdg_state_file!("suspended_until")) {
		Ok(s) => jiff::Timestamp::now() < s.parse::<jiff::Timestamp>().expect("written by `suspend`"),
		Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
		Err(e) => panic!("reading suspend lock: {e}"),
	}
}
/// Get current display settings from wlr_gamma_service
fn get_current_display_settings() -> Option<DisplaySettings> {
	let extra_characters: &[_] = &['(', ')', ','];

	let temp_output = cmd("gdbus call -e -d net.zoidplex.wlr_gamma_service -o /net/zoidplex/wlr_gamma_service -m net.zoidplex.wlr_gamma_service.temperature.get");
	let temperature: f32 = String::from_utf8_lossy(&temp_output.stdout).trim().trim_matches(extra_characters).parse().ok()?;

	let bright_output = cmd("gdbus call -e -d net.zoidplex.wlr_gamma_service -o /net/zoidplex/wlr_gamma_service -m net.zoidplex.wlr_gamma_service.brightness.get");
	let brightness: f32 = String::from_utf8_lossy(&bright_output.stdout).trim().trim_matches(extra_characters).parse().ok()?;

	Some(DisplaySettings { temperature, brightness })
}

/// Apply display settings via wlr_gamma_service, as one table so a change can't land half-applied
fn apply_display_settings(display: &DisplaySettings) {
	cmd(format!(
		"gdbus call -e -d net.zoidplex.wlr_gamma_service -o /net/zoidplex/wlr_gamma_service -m net.zoidplex.wlr_gamma_service.gamma.set {:.0} {}",
		display.temperature, display.brightness
	));
}

fn start(settings: Arc<LiveSettings>, waketime: Waketime) {
	let config = settings.config().unwrap();
	let interval_m = config.update_interval_m;

	// sync to interval-aligned minute boundary offset by waketime
	let good_minutes_small = (waketime.minutes + 1) % interval_m; // +1 is offset of the cycle by 1m, to prevent bugs from having undecisive behavior on definition borders
	let good_minutes_big = good_minutes_small + interval_m;
	let m = Zoned::now().minute() as u32;
	let wait_to_sync_m = if m <= good_minutes_small && good_minutes_small != 0 {
		good_minutes_small - m
	} else if m <= good_minutes_big {
		good_minutes_big - m
	} else {
		good_minutes_small + 60 - m
	};
	set_redshift(&settings, &waketime);
	std::thread::sleep(std::time::Duration::from_secs(wait_to_sync_m as u64 * 60));
	//LOOP: daemon, runs until killed
	loop {
		set_redshift(&settings, &waketime);
		let config = settings.config().unwrap();
		std::thread::sleep(std::time::Duration::from_secs(config.update_interval_m as u64 * 60));
	}
}

fn set_redshift(settings: &Arc<LiveSettings>, waketime: &Waketime) {
	if suspended() {
		info!("suspended, not acting");
		return;
	}
	let config = settings.config().unwrap();
	let now = Zoned::now();
	let eval = evaluate_time(now.hour() as u32, now.minute() as u32, waketime, config.redshift_duration, config.steps);

	let target = calculate_display_settings(eval.redshift, config.steps, config.brightness_range, config.temperature_range);
	let current = get_current_display_settings();

	info!(
		now_shifted = eval.now_shifted,
		section = %eval.day_section,
		redshift = eval.redshift,
		target_brightness = target.brightness,
		target_temperature = target.temperature,
		current_brightness = current.as_ref().map(|c| c.brightness),
		current_temperature = current.as_ref().map(|c| c.temperature),
		"evaluating redshift"
	);

	if eval.redshift != 0. {
		let should_apply = current
			.as_ref()
			.map(|curr| target.temperature < curr.temperature && target.brightness < curr.brightness)
			.unwrap_or(true);

		if should_apply {
			info!(brightness = target.brightness, temperature = target.temperature, "applying display settings");
			apply_display_settings(&target);
			let previous = current.map(|c| format!(" {} {}", c.temperature, c.brightness)).unwrap_or_default(); // empty: what we replaced is unknown, `suspend` refuses to roll back
			std::fs::write(v_utils::xdg_runtime_file!("last_apply"), format!("{}{previous}", jiff::Timestamp::now())).unwrap();
		} else {
			info!("skipping apply: current values already lower or equal");
		}
	}
}

fn cmd<S>(command: S) -> Output
where
	S: AsRef<OsStr>, {
	let output = Command::new("sh").arg("-c").arg(command).output().unwrap();
	output
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Generates a snapshot of time evaluations from 12:00 to 24:00 (midnight)
	/// with waketime set to 6:00 and redshift_duration = 4h
	#[test]
	fn test_time_evaluation_12h_to_24h() {
		let waketime = Waketime { hours: 6, minutes: 0 };
		let redshift_duration = Timeframe::from("4h");
		// Example config ranges (typical values)
		let brightness_range = (0.5, 1.0);
		let temperature_range = (2500_usize, 6500_usize);

		let mut output = String::new();
		output.push_str("Time evaluation from 12:00 to 24:00 with waketime=6:00, redshift_duration=4h\n");
		output.push_str("Config: brightness=[0.5, 1.0], temperature=[2500K, 6500K]\n");
		output.push_str("========================================================================\n\n");

		// 12:00 to 24:00 (we use 0:00 for midnight)
		for hour in 12..=23 {
			for minute in [0, 30] {
				let eval = evaluate_time(hour, minute, &waketime, redshift_duration, 20);
				let display = calculate_display_settings(eval.redshift, 20, brightness_range, temperature_range);
				output.push_str(&format!(
					"{hour:02}:{minute:02} -> section={:8}, redshift={:5.2}, temp={:6.0}K, brightness={:.2}\n",
					eval.day_section, eval.redshift, display.temperature, display.brightness
				));
			}
		}
		// Add midnight (00:00)
		let eval = evaluate_time(0, 0, &waketime, redshift_duration, 20);
		let display = calculate_display_settings(eval.redshift, 20, brightness_range, temperature_range);
		output.push_str(&format!(
			"{:02}:{:02} -> section={:8}, redshift={:5.2}, temp={:6.0}K, brightness={:.2}\n",
			0, 0, eval.day_section, eval.redshift, display.temperature, display.brightness
		));

		insta::assert_snapshot!(output, @"
		Time evaluation from 12:00 to 24:00 with waketime=6:00, redshift_duration=4h
		Config: brightness=[0.5, 1.0], temperature=[2500K, 6500K]
		========================================================================

		12:00 -> section=day, redshift= 0.00, temp=  6500K, brightness=1.00
		12:30 -> section=day, redshift= 0.00, temp=  6500K, brightness=1.00
		13:00 -> section=day, redshift= 0.00, temp=  6500K, brightness=1.00
		13:30 -> section=day, redshift= 0.00, temp=  6500K, brightness=1.00
		14:00 -> section=day, redshift= 0.00, temp=  6500K, brightness=1.00
		14:30 -> section=day, redshift= 0.00, temp=  6500K, brightness=1.00
		15:00 -> section=day, redshift= 0.00, temp=  6500K, brightness=1.00
		15:30 -> section=day, redshift= 0.00, temp=  6500K, brightness=1.00
		16:00 -> section=day, redshift= 0.00, temp=  6500K, brightness=1.00
		16:30 -> section=day, redshift= 0.00, temp=  6500K, brightness=1.00
		17:00 -> section=evening, redshift= 0.00, temp=  6500K, brightness=1.00
		17:30 -> section=evening, redshift= 0.00, temp=  6500K, brightness=1.00
		18:00 -> section=evening, redshift= 0.00, temp=  6500K, brightness=1.00
		18:30 -> section=evening, redshift= 2.50, temp=  6000K, brightness=0.94
		19:00 -> section=evening, redshift= 5.00, temp=  5500K, brightness=0.88
		19:30 -> section=evening, redshift= 7.50, temp=  5000K, brightness=0.81
		20:00 -> section=evening, redshift=10.00, temp=  4500K, brightness=0.75
		20:30 -> section=evening, redshift=12.50, temp=  4000K, brightness=0.69
		21:00 -> section=evening, redshift=15.00, temp=  3500K, brightness=0.62
		21:30 -> section=evening, redshift=17.50, temp=  3000K, brightness=0.56
		22:00 -> section=evening, redshift=20.00, temp=  2500K, brightness=0.50
		22:30 -> section=night, redshift=20.00, temp=  2500K, brightness=0.50
		23:00 -> section=night, redshift=20.00, temp=  2500K, brightness=0.50
		23:30 -> section=night, redshift=20.00, temp=  2500K, brightness=0.50
		00:00 -> section=night, redshift=20.00, temp=  2500K, brightness=0.50
		");
	}
}
