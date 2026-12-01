//! What a Matter device's entry in `config.json` holds (its `config`, opaque
//! to everything but this driver). No secret: the fabric's keys are in the
//! fabric's own files (`fabric.rs`).

use std::net::SocketAddr;

use serde::{Deserialize, Serialize};
use vesta_core::{DriverError, EndpointId, EndpointType};

/// One Matter device on the home's fabric.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatterConfig {
    /// Its node id on the home's fabric.
    pub node_id: u64,
    /// The fabric index the device gave the home's fabric when it was
    /// added: what `RemoveFabric` names to take VESTA off it.
    pub fabric_index: u8,
    /// Whether the device's maker was confirmed (attestation, `matter.md`
    /// section 7). Until step 2 of the plan nothing sets it: no build a
    /// household uses can add a Matter device yet.
    #[serde(default)]
    pub verified: bool,
    /// Where it answered last: tried first, before looking it up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<SocketAddr>,
    /// What VESTA shows of it, one entry per Matter endpoint it maps.
    pub endpoints: Vec<MatterEndpoint>,
}

/// One of the device's endpoints, as it was described when it was added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatterEndpoint {
    /// VESTA's endpoint id (`main` for a device with one).
    pub id: EndpointId,
    /// The Matter endpoint number.
    pub endpoint: u16,
    #[serde(rename = "type")]
    pub endpoint_type: EndpointType,
    /// What it was called when it was added (the household renames it).
    pub name: String,
    /// The On/Off cluster.
    #[serde(default)]
    pub on_off: bool,
    /// Level Control.
    #[serde(default)]
    pub level: bool,
    /// Color Control with the colour-temperature feature, and its range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_temperature: Option<KelvinRange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KelvinRange {
    pub min_kelvin: u16,
    pub max_kelvin: u16,
}

impl MatterConfig {
    pub fn from_value(value: &serde_json::Value) -> Result<Self, DriverError> {
        let config: Self = serde_json::from_value(value.clone())
            .map_err(|error| DriverError::InvalidConfig(error.to_string()))?;
        if config.endpoints.is_empty() {
            return Err(DriverError::InvalidConfig(
                "a Matter device needs at least one endpoint".to_owned(),
            ));
        }
        if config.fabric_index == 0 {
            return Err(DriverError::InvalidConfig(
                "a Matter device's fabric index is never 0".to_owned(),
            ));
        }
        let mut ids = std::collections::BTreeSet::new();
        let mut numbers = std::collections::BTreeSet::new();
        for endpoint in &config.endpoints {
            if !ids.insert(endpoint.id.as_str()) || !numbers.insert(endpoint.endpoint) {
                return Err(DriverError::InvalidConfig(
                    "a Matter device lists an endpoint twice".to_owned(),
                ));
            }
            if !config.verified && endpoint.endpoint_type.guards_access() {
                return Err(DriverError::InvalidConfig(
                    "a Matter device that could not prove who made it is never a door, gate or lock"
                        .to_owned(),
                ));
            }
            if let Some(range) = endpoint.color_temperature
                && (range.min_kelvin == 0 || range.min_kelvin > range.max_kelvin)
            {
                return Err(DriverError::InvalidConfig(
                    "a Matter device's white-tone range is the wrong way round".to_owned(),
                ));
            }
        }
        Ok(config)
    }

    pub fn endpoint(&self, id: &EndpointId) -> Option<&MatterEndpoint> {
        self.endpoints.iter().find(|e| &e.id == id)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_config_reads_back_and_refuses_what_is_not_one() {
        let value = serde_json::json!({
            "node_id": 16,
            "fabric_index": 2,
            "address": "[::1]:5540",
            "endpoints": [{
                "id": "main", "endpoint": 1, "type": "light", "name": "Light",
                "on_off": true, "level": true,
                "color_temperature": { "min_kelvin": 2000, "max_kelvin": 6500 }
            }]
        });
        let config = MatterConfig::from_value(&value).unwrap();
        assert_eq!(config.node_id, 16);
        assert!(!config.verified);
        assert_eq!(
            serde_json::to_value(&config).unwrap()["endpoints"],
            value["endpoints"]
        );

        let no_endpoints = serde_json::json!({ "node_id": 16, "fabric_index": 2, "endpoints": [] });
        assert!(MatterConfig::from_value(&no_endpoints).is_err());
        let fabric_zero = serde_json::json!({ "node_id": 16, "fabric_index": 0, "endpoints": value["endpoints"] });
        assert!(MatterConfig::from_value(&fabric_zero).is_err());
        let unknown = serde_json::json!({ "node_id": 16, "fabric_index": 2, "endpoints": value["endpoints"], "password": "x" });
        assert!(MatterConfig::from_value(&unknown).is_err());

        let mut twice = value.clone();
        let first = twice["endpoints"][0].clone();
        twice["endpoints"].as_array_mut().unwrap().push(first);
        assert!(MatterConfig::from_value(&twice).is_err());
        let mut inverted = value.clone();
        inverted["endpoints"][0]["color_temperature"] =
            serde_json::json!({ "min_kelvin": 6500, "max_kelvin": 2000 });
        assert!(MatterConfig::from_value(&inverted).is_err());

        // Never a door, gate or lock unless verified (D3).
        let mut door = value.clone();
        door["endpoints"][0]["type"] = serde_json::json!("garage_door");
        assert!(MatterConfig::from_value(&door).is_err());
        door["verified"] = serde_json::json!(true);
        assert!(MatterConfig::from_value(&door).is_ok());
    }
}
