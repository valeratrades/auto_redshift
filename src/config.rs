use clap::Parser;
use serde::{Deserialize, Deserializer};
use v_utils::{
	Timeframe,
	macros::{LiveSettings, MyConfigPrimitives, Settings},
};

/// CLI struct with SettingsFlags for clap integration
#[derive(Debug, Parser)]
#[command(author, version, about, long_about = None)]
pub struct Cli {
	#[clap(flatten)]
	pub settings_flags: SettingsFlags,
	#[command(subcommand)]
	pub command: Commands,
}
#[derive(Debug, clap::Subcommand)]
pub enum Commands {
	Start {
		waketime: Waketime,
	},
	/// Debug: set a specific redshift value and exit
	Dbg {
		redshift: f32,
	},
	/// Debug: run through a whole day from waketime, compressed into `duration`
	Lapse(LapseArgs),
	/// Stop acting for `duration`, or until reboot when omitted
	Suspend(SuspendArgs),
}
#[derive(Clone, Debug, clap::Subcommand)]
pub enum SuspendAction {
	/// Lift any active suspend
	#[command(visible_aliases = ["remove", "revoke", "undo"])]
	Lift,
}
#[derive(Clone, Debug, clap::Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct SuspendArgs {
	pub duration: Option<Timeframe>,
	#[command(subcommand)]
	pub action: Option<SuspendAction>,
}
#[derive(Clone, Debug, clap::Args)]
pub struct LapseArgs {
	#[arg(short, long, default_value = "5s")]
	pub duration: Timeframe,
	pub waketime: Waketime,
}
#[derive(Clone, Debug, LiveSettings, MyConfigPrimitives, Settings)]
pub struct AppConfig {
	#[serde(deserialize_with = "deserialize_tuple")]
	#[settings(skip)]
	pub brightness_range: (f32, f32),
	#[serde(deserialize_with = "deserialize_tuple")]
	#[settings(skip)]
	pub temperature_range: (usize, usize),
	/// Minutes between brightness adjustments
	#[settings(default = 10)]
	pub update_interval_m: u32,
	/// Ramp from 0 to max redshift, ending at waketime-8h
	#[settings(default = "4h".into())]
	pub redshift_duration: Timeframe,
	/// Redshift value at full night; brightness and temperature ranges are split into this many steps
	#[settings(default = 20)]
	pub steps: u32,
	/// `suspend` rolls back a change the daemon applied within this long before it
	#[settings(default = "30s".into())]
	pub suspend_rollback: Timeframe,
}

#[derive(Clone, Copy, Debug)]
pub struct Waketime {
	pub hours: u32,
	pub minutes: u32,
}
fn deserialize_tuple<'de, D, T>(deserializer: D) -> Result<(T, T), D::Error>
where
	D: Deserializer<'de>,
	T: Deserialize<'de> + Copy, {
	let vec = Vec::<T>::deserialize(deserializer)?;
	if vec.len() != 2 {
		return Err(serde::de::Error::custom("Expected a tuple of 2 elements"));
	}
	Ok((vec[0], vec[1]))
}

impl From<String> for Waketime {
	fn from(s: String) -> Self {
		let split: Vec<_> = s.split(':').collect();
		assert!(split.len() == 2, "ERROR: waketime should be supplied in the format: \"%H:%M\"");
		let hours = split[0].parse().unwrap();
		let minutes = split[1].parse().unwrap();
		Waketime { hours, minutes }
	}
}
