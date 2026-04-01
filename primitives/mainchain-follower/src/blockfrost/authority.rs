// This file is part of midnight-node.
// Copyright (C) Midnight Foundation
// SPDX-License-Identifier: Apache-2.0
// Licensed under the Apache License, Version 2.0 (the "License");
// You may not use this file except in compliance with the License.
// You may obtain a copy of the License at
// http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

use super::client::BlockfrostClient;
use crate::FederatedAuthorityObservationDataSource;
use cardano_serialization_lib::PlutusData;
use midnight_primitives_federated_authority_observation::{
	AuthoritiesData, AuthorityMemberPublicKey, FederatedAuthorityData,
	FederatedAuthorityObservationConfig, GovernanceAuthorityDatumR0, GovernanceAuthorityDatums,
};
use sidechain_domain::{McBlockHash, PolicyId};

/// Blockfrost-backed implementation of [`FederatedAuthorityObservationDataSource`].
///
/// Queries the most recently unspent governance UTxO at each governance body address
/// using the Blockfrost-compatible API (dolos MiniBF or Blockfrost.io).
///
/// # Historical query limitation
/// The current implementation returns the *currently* unspent governance UTxO, not
/// necessarily the one that was active at `mc_block_hash`. For a live node tracking the
/// chain tip this is correct; historical back-filling would require reconstructing UTxO
/// state from transaction history.
pub struct BlockfrostAuthorityDataSource {
	pub client: BlockfrostClient,
}

impl BlockfrostAuthorityDataSource {
	pub fn new(client: BlockfrostClient) -> Self {
		Self { client }
	}

	async fn fetch_governance_utxo(
		&self,
		address: &str,
		policy_id: &PolicyId,
	) -> Result<Option<PlutusData>, Box<dyn std::error::Error + Send + Sync>> {
		let policy_hex = hex::encode(policy_id.0);

		// Fetch all current UTxOs at the address, ordered most-recent first.
		// We then take the first one whose amounts contain the governance policy token.
		let utxos = self.client.address_utxos(address, "desc", 100).await?;

		let governance_utxo = utxos
			.into_iter()
			.find(|u| u.amount.iter().any(|a| a.unit.starts_with(&policy_hex)));

		let Some(utxo) = governance_utxo else {
			return Ok(None);
		};

		// Resolve the datum from the UTxO
		if let Some(hex) = &utxo.inline_datum {
			let bytes = hex::decode(hex)?;
			let datum = PlutusData::from_bytes(bytes)
				.map_err(|e| format!("PlutusData::from_bytes for inline datum: {e:?}"))?;
			return Ok(Some(datum));
		}
		if let Some(hash) = &utxo.data_hash
			&& let Some(cbor) = self.client.datum_cbor(hash).await? {
				let bytes = hex::decode(&cbor.cbor)?;
				let datum = PlutusData::from_bytes(bytes)
					.map_err(|e| format!("PlutusData::from_bytes for datum hash {hash}: {e:?}"))?;
				return Ok(Some(datum));
			}
		Ok(None)
	}

	/// Decode the governance body's Plutus datum into [`GovernanceAuthorityDatums`].
	///
	/// Expected format (VersionedMultisig with `@list` annotation):
	/// ```text
	/// [
	///   [total_signers: Int, {CborBytes → Sr25519PubKey}],  // Multisig (@list)
	///   logic_round: Int
	/// ]
	/// ```
	fn decode_governance_datum(
		datum: &PlutusData,
	) -> Result<GovernanceAuthorityDatums, Box<dyn std::error::Error + Send + Sync>> {
		let versioned_list: Vec<PlutusData> = datum
			.as_list()
			.ok_or("Expected PlutusData to be a list (VersionedMultisig with @list annotation)")?
			.into_iter()
			.cloned()
			.collect();

		if versioned_list.len() < 2 {
			return Err(format!(
				"Expected at least 2 elements in VersionedMultisig list, got {}",
				versioned_list.len()
			)
			.into());
		}

		let data_field = versioned_list.first().ok_or("Expected index 0 to exist")?;
		let data_list: Vec<PlutusData> = data_field
			.as_list()
			.ok_or("Expected 'data' field (Multisig) to be a list")?
			.into_iter()
			.cloned()
			.collect();

		if data_list.len() < 2 {
			return Err(format!(
				"Expected at least 2 elements in Multisig list, got {}",
				data_list.len()
			)
			.into());
		}

		let round_field = versioned_list.get(1).ok_or("Expected index 1 to exist")?;
		let round_u64: u64 = round_field
			.as_integer()
			.ok_or("Expected 'logic_round' to be an integer")?
			.as_u64()
			.ok_or("Expected 'logic_round' to be non-negative and fit in u64")?
			.into();
		let round =
			u8::try_from(round_u64).map_err(|_| "Expected 'logic_round' to fit in u8")?;

		let members_data =
			data_list.get(1).ok_or("Expected index 1 to exist in Multisig list")?;
		let members_map =
			members_data.as_map().ok_or("Expected second Multisig element to be a map")?;

		let keys: Vec<PlutusData> = members_map.keys().into_iter().cloned().collect();
		let mut authority_members: Vec<(AuthorityMemberPublicKey, PolicyId)> = Vec::new();

		for i in 0..keys.len() {
			let key = keys.get(i).ok_or_else(|| format!("Key index {i} not found"))?;
			let key_bytes = match key.as_bytes() {
				Some(b) => b,
				None => {
					log::warn!("Map key at index {i} is not bytes, skipping");
					continue;
				},
			};
			if key_bytes.len() != 32 {
				return Err(format!(
					"Expected 32 bytes for Cardano public key hash, got {}",
					key_bytes.len()
				)
				.into());
			}
			let mut policy_bytes = [0u8; 28];
			policy_bytes.copy_from_slice(&key_bytes[4..32]);
			let mainchain_member = PolicyId(policy_bytes);

			let values = match members_map.get(key) {
				Some(v) => v,
				None => continue,
			};
			let value_data = match values.get(0) {
				Some(v) => v,
				None => {
					log::warn!("Map value at index {i} is empty, skipping");
					continue;
				},
			};
			let sr25519_bytes = match value_data.as_bytes() {
				Some(b) => b,
				None => {
					log::warn!("Map value at index {i} is not bytes, skipping");
					continue;
				},
			};
			if sr25519_bytes.len() != 32 {
				return Err(format!(
					"Expected 32 bytes for Sr25519 public key, got {}",
					sr25519_bytes.len()
				)
				.into());
			}
			authority_members
				.push((AuthorityMemberPublicKey(sr25519_bytes.to_vec()), mainchain_member));
		}

		Ok(GovernanceAuthorityDatums::R0(GovernanceAuthorityDatumR0 {
			authorities: authority_members,
			round,
		}))
	}
}

#[async_trait::async_trait]
impl FederatedAuthorityObservationDataSource for BlockfrostAuthorityDataSource {
	async fn get_federated_authority_data(
		&self,
		config: &FederatedAuthorityObservationConfig,
		mc_block_hash: &McBlockHash,
	) -> Result<FederatedAuthorityData, Box<dyn std::error::Error + Send + Sync>> {
		log::debug!(
			"get_federated_authority_data called with mc_block_hash={:?}",
			mc_block_hash
		);

		let (council_datum, tc_datum) = tokio::try_join!(
			self.fetch_governance_utxo(&config.council.address, &config.council.policy_id),
			self.fetch_governance_utxo(
				&config.technical_committee.address,
				&config.technical_committee.policy_id
			),
		)?;

		let council_authorities: AuthoritiesData = match council_datum {
			Some(ref datum) => match Self::decode_governance_datum(datum) {
				Ok(decoded) => AuthoritiesData::from(decoded),
				Err(e) => {
					log::warn!(
						"Failed to decode council datum (address: {}): {}. Using empty list.",
						config.council.address,
						e
					);
					AuthoritiesData { authorities: vec![], round: 0 }
				},
			},
			None => {
				log::warn!(
					"No council governance UTxO found (address: {}, policy: {}). Using empty list.",
					config.council.address,
					config.council.policy_id,
				);
				AuthoritiesData { authorities: vec![], round: 0 }
			},
		};

		let technical_committee_authorities: AuthoritiesData = match tc_datum {
			Some(ref datum) => match Self::decode_governance_datum(datum) {
				Ok(decoded) => AuthoritiesData::from(decoded),
				Err(e) => {
					log::warn!(
						"Failed to decode technical committee datum (address: {}): {}. Using empty list.",
						config.technical_committee.address,
						e
					);
					AuthoritiesData { authorities: vec![], round: 0 }
				},
			},
			None => {
				log::warn!(
					"No technical committee UTxO found (address: {}, policy: {}). Using empty list.",
					config.technical_committee.address,
					config.technical_committee.policy_id,
				);
				AuthoritiesData { authorities: vec![], round: 0 }
			},
		};

		Ok(FederatedAuthorityData {
			council_authorities,
			technical_committee_authorities,
			mc_block_hash: mc_block_hash.clone(),
		})
	}
}
