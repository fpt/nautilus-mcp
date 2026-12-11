//! The devices one server drives, and which of them a call means.
//!
//! A harness often has more than one phone on the bench — a handheld running a
//! game beside an old phone running something else. Binding only "the one
//! attached device" made the second cable switch the Android tools off
//! altogether. A [`DeviceSet`] binds them all, and every tool names its target
//! with a `device` argument.
//!
//! # Never guess
//!
//! With one device bound, `device` may be left out: there is nothing to choose.
//! With several, leaving it out is an error that lists them. Picking the first,
//! or the last used, would mean a tap meant for one phone silently lands on
//! another — and a tap always reports success, so nothing would say so.
//!
//! # Naming a device
//!
//! By serial, exactly; or by model as adb reports it (`Xperia_SP`), ignoring
//! case; or by any part of either that matches exactly one device (`xperia`,
//! `retroid`). A name that matches two is an error naming both.

use std::sync::Arc;

use serde_json::{json, Value};

use super::device::{describe_infos, Device, DeviceInfo};
use crate::NautilusError;

/// The argument every device-bound tool takes.
pub const DEVICE_ARG: &str = "device";

pub struct DeviceSet {
    devices: Vec<Arc<Device>>,
    /// Attached but not usable when the set was bound (e.g. `unauthorized`).
    skipped: Vec<DeviceInfo>,
}

impl DeviceSet {
    /// Bind what `spec` names; see [`Device::resolve_all`].
    pub fn resolve(spec: &str) -> Result<Self, NautilusError> {
        let (devices, skipped) = Device::resolve_all(spec)?;
        if devices.is_empty() {
            return Err(NautilusError::ConfigError(format!(
                "no Android device named in {spec:?}"
            )));
        }
        Ok(Self::new(devices, skipped))
    }

    pub fn new(devices: Vec<Device>, skipped: Vec<DeviceInfo>) -> Self {
        Self {
            devices: devices.into_iter().map(Arc::new).collect(),
            skipped,
        }
    }

    /// One device, for callers that already hold it.
    pub fn single(device: Arc<Device>) -> Self {
        Self {
            devices: vec![device],
            skipped: Vec::new(),
        }
    }

    pub fn devices(&self) -> &[Arc<Device>] {
        &self.devices
    }

    pub fn skipped(&self) -> &[DeviceInfo] {
        &self.skipped
    }

    pub fn len(&self) -> usize {
        self.devices.len()
    }

    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    /// More than one device, so calls must say which.
    pub fn is_multi(&self) -> bool {
        self.devices.len() > 1
    }

    /// `YT910S8MLR (Xperia_SP), 71646875653313 (Retroid_Pocket_3_Plus)`.
    pub fn describe(&self) -> String {
        self.devices
            .iter()
            .map(|d| d.label())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// A one-line account for a startup note: what was bound, and what was not.
    pub fn summary(&self) -> String {
        let mut s = format!(
            "{} Android device{}: {}",
            self.len(),
            if self.len() == 1 { "" } else { "s" },
            self.describe()
        );
        if !self.skipped.is_empty() {
            s.push_str(&format!(
                "; not bound: {} (accept the 'Allow USB debugging' prompt, then refresh)",
                describe_infos(&self.skipped)
            ));
        }
        s
    }

    /// The device a call's arguments name. See the module docs for the rules.
    pub fn pick(&self, args: &Value) -> Result<&Arc<Device>, NautilusError> {
        let requested = match args.get(DEVICE_ARG) {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.trim().is_empty() => None,
            Some(Value::String(s)) => Some(s.trim()),
            Some(other) => {
                return Err(NautilusError::ConfigError(format!(
                    "`{DEVICE_ARG}` must be a string (a serial or model), not {other}"
                )))
            }
        };
        self.pick_named(requested)
    }

    pub fn pick_named(&self, requested: Option<&str>) -> Result<&Arc<Device>, NautilusError> {
        let Some(name) = requested else {
            return match self.devices.as_slice() {
                [only] => Ok(only),
                _ => Err(NautilusError::ConfigError(format!(
                    "{} Android devices are bound; say which with `{DEVICE_ARG}` (a serial or \
                     model): {}",
                    self.len(),
                    self.describe()
                ))),
            };
        };

        if let Some(d) = self.devices.iter().find(|d| d.serial() == Some(name)) {
            return Ok(d);
        }
        // An exact model is a shortcut only when it names one device: two
        // phones of the same model are exactly the bench where guessing hurts.
        let same_model: Vec<&Arc<Device>> = self
            .devices
            .iter()
            .filter(|d| d.model().is_some_and(|m| m.eq_ignore_ascii_case(name)))
            .collect();
        match same_model.as_slice() {
            [one] => return Ok(one),
            [] => {}
            many => return Err(self.ambiguous(name, many)),
        }

        let needle = name.to_ascii_lowercase();
        let hits: Vec<&Arc<Device>> = self
            .devices
            .iter()
            .filter(|d| {
                let has =
                    |s: Option<&str>| s.is_some_and(|s| s.to_ascii_lowercase().contains(&needle));
                has(d.serial()) || has(d.model())
            })
            .collect();
        match hits.as_slice() {
            [one] => Ok(one),
            [] => Err(NautilusError::ConfigError(format!(
                "no bound Android device matches {name:?}. Bound: {}{}",
                self.describe(),
                if self.skipped.is_empty() {
                    String::new()
                } else {
                    format!(
                        ". Attached but not usable: {}",
                        describe_infos(&self.skipped)
                    )
                }
            ))),
            many => Err(self.ambiguous(name, many)),
        }
    }

    fn ambiguous(&self, name: &str, many: &[&Arc<Device>]) -> NautilusError {
        NautilusError::ConfigError(format!(
            "{name:?} matches {} devices: {}. Use the serial.",
            many.len(),
            many.iter()
                .map(|d| d.label())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }

    /// Add the `device` argument to a tool's schema — required when there is a
    /// choice to make, optional (and so harmless) when there is not.
    pub fn with_device_arg(&self, mut schema: Value) -> Value {
        let description = if self.is_multi() {
            format!(
                "Which Android device: a serial or model, or any unique part of one. Bound: {}.",
                self.describe()
            )
        } else {
            format!(
                "Which Android device. Optional: only {} is bound.",
                self.describe()
            )
        };
        if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
            props.insert(
                DEVICE_ARG.to_string(),
                json!({ "type": "string", "description": description }),
            );
        }
        if self.is_multi() {
            if let Some(obj) = schema.as_object_mut() {
                let required = obj.entry("required").or_insert_with(|| json!([]));
                if let Some(list) = required.as_array_mut() {
                    list.push(json!(DEVICE_ARG));
                }
            }
        }
        schema
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(devices: &[(&str, Option<&str>)]) -> DeviceSet {
        DeviceSet::new(
            devices
                .iter()
                .map(|(s, m)| Device::new(Some(s.to_string())).with_model(m.map(str::to_string)))
                .collect(),
            Vec::new(),
        )
    }

    fn bench() -> DeviceSet {
        set(&[
            ("YT910S8MLR", Some("Xperia_SP")),
            ("71646875653313", Some("Retroid_Pocket_3_Plus")),
        ])
    }

    fn picked(s: &DeviceSet, args: Value) -> Result<String, String> {
        s.pick(&args)
            .map(|d| d.serial().unwrap().to_string())
            .map_err(|e| e.to_string())
    }

    #[test]
    fn one_device_needs_no_name() {
        let s = set(&[("ABC", None)]);
        assert_eq!(picked(&s, json!({})).unwrap(), "ABC");
        assert_eq!(picked(&s, json!({"device": ""})).unwrap(), "ABC");
        assert_eq!(picked(&s, json!({"device": "ABC"})).unwrap(), "ABC");
    }

    /// The whole point: with two phones, an unnamed tap must not land anywhere.
    #[test]
    fn several_devices_refuse_to_guess_and_list_the_choices() {
        let err = picked(&bench(), json!({})).unwrap_err();
        assert!(err.contains("2 Android devices"), "{err}");
        assert!(err.contains("YT910S8MLR (Xperia_SP)"), "{err}");
        assert!(
            err.contains("71646875653313 (Retroid_Pocket_3_Plus)"),
            "{err}"
        );
    }

    #[test]
    fn devices_are_named_by_serial_model_or_a_unique_part() {
        let s = bench();
        assert_eq!(
            picked(&s, json!({"device": "YT910S8MLR"})).unwrap(),
            "YT910S8MLR"
        );
        assert_eq!(
            picked(&s, json!({"device": "xperia_sp"})).unwrap(),
            "YT910S8MLR"
        );
        assert_eq!(
            picked(&s, json!({"device": "Retroid"})).unwrap(),
            "71646875653313"
        );
        assert_eq!(
            picked(&s, json!({"device": " 7164 "})).unwrap(),
            "71646875653313"
        );
    }

    #[test]
    fn an_exact_serial_wins_over_a_partial_match_elsewhere() {
        let s = set(&[("AB", None), ("ABC", None)]);
        assert_eq!(picked(&s, json!({"device": "AB"})).unwrap(), "AB");
        let err = picked(&s, json!({"device": "A"})).unwrap_err();
        assert!(err.contains("matches 2 devices"), "{err}");
    }

    #[test]
    fn two_devices_of_one_model_are_ambiguous_by_model() {
        let s = set(&[
            ("AAAA0001", Some("Xperia_SP")),
            ("BBBB0002", Some("Xperia_SP")),
        ]);
        for name in ["Xperia_SP", "xperia_sp", "xperia"] {
            let err = picked(&s, json!({ "device": name })).unwrap_err();
            assert!(err.contains("matches 2 devices"), "{name}: {err}");
        }
        assert_eq!(
            picked(&s, json!({ "device": "BBBB0002" })).unwrap(),
            "BBBB0002"
        );
    }

    #[test]
    fn an_unknown_name_says_what_is_bound() {
        let err = picked(&bench(), json!({"device": "pixel"})).unwrap_err();
        assert!(
            err.contains("no bound Android device matches \"pixel\""),
            "{err}"
        );
        assert!(err.contains("Xperia_SP"), "{err}");
        assert!(picked(&bench(), json!({"device": 3})).is_err());
    }

    #[test]
    fn the_device_argument_is_required_only_when_there_is_a_choice() {
        let base = json!({ "type": "object", "properties": { "x": {"type": "number"} },
                           "required": ["x"] });
        let multi = bench().with_device_arg(base.clone());
        assert_eq!(multi["required"], json!(["x", "device"]));
        assert!(multi["properties"]["device"]["description"]
            .as_str()
            .unwrap()
            .contains("Retroid_Pocket_3_Plus"));

        let single = set(&[("ABC", None)]).with_device_arg(base);
        assert_eq!(single["required"], json!(["x"]));
        assert!(single["properties"].get("device").is_some());

        // A schema without a `required` list gains one.
        let bare = bench().with_device_arg(json!({ "type": "object", "properties": {} }));
        assert_eq!(bare["required"], json!(["device"]));
    }

    #[test]
    fn the_summary_names_devices_that_could_not_be_bound() {
        let s = DeviceSet::new(
            vec![Device::new(Some("ABC".into()))],
            vec![DeviceInfo {
                serial: "DEF".into(),
                state: "unauthorized".into(),
                model: None,
            }],
        );
        let text = s.summary();
        assert!(text.starts_with("1 Android device: ABC"), "{text}");
        assert!(text.contains("DEF (unauthorized)"), "{text}");
    }
}
