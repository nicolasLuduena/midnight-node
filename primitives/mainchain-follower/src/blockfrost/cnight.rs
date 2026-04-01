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
use super::types::{Amount, TxUtxos};
use crate::{
	CreateData, DeregistrationData, MidnightCNightObservationDataSource, ObservedUtxo,
	ObservedUtxoData, ObservedUtxoHeader, RegistrationData, SpendData, UtxoIndexInTx,
};
use cardano_serialization_lib::{
	Address, BaseAddress, ConstrPlutusData, Credential, Ed25519KeyHash, EnterpriseAddress,
	PlutusData, RewardAddress, ScriptHash,
};
use midnight_primitives_cnight_observation::{
	CNightAddresses, CardanoPosition, CardanoRewardAddressBytes, DustPublicKeyBytes, ObservedUtxos,
	TimestampUnixMillis,
};
use sidechain_domain::{McBlockHash, McTxHash};
use std::collections::{HashMap, HashSet};

/// Blockfrost-backed implementation of [`MidnightCNightObservationDataSource`].
///
/// Connects to a Blockfrost-compatible API (dolos MiniBF or Blockfrost.io) to observe
/// cNIGHT registration/deregistration events and native asset create/spend events on Cardano.
pub struct BlockfrostCNightDataSource {
	pub client: BlockfrostClient,
}

impl BlockfrostCNightDataSource {
	pub fn new(client: BlockfrostClient) -> Self {
		Self { client }
	}

	/// Resolve a Plutus datum from either an inline datum (hex CBOR) or a datum hash reference.
	async fn resolve_datum(
		&self,
		inline_datum: &Option<String>,
		data_hash: &Option<String>,
	) -> Result<Option<PlutusData>, Box<dyn std::error::Error + Send + Sync>> {
		if let Some(hex) = inline_datum {
			let bytes = hex::decode(hex)?;
			let datum = PlutusData::from_bytes(bytes)
				.map_err(|e| format!("PlutusData::from_bytes: {e:?}"))?;
			return Ok(Some(datum));
		}
		if let Some(hash) = data_hash
			&& let Some(cbor) = self.client.datum_cbor(hash).await?
		{
			let bytes = hex::decode(&cbor.cbor)?;
			let datum = PlutusData::from_bytes(bytes)
				.map_err(|e| format!("PlutusData::from_bytes for hash {hash}: {e:?}"))?;
			return Ok(Some(datum));
		}
		Ok(None)
	}
}

// ── Errors ────────────────────────────────────────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum CNightBlockfrostError {
	#[error("Invalid mapping_validator_address: {0}")]
	InvalidAddress(String),
	#[error("mapping_validator_address is not an EnterpriseAddress")]
	NotEnterpriseAddress,
	#[error("mapping_validator_address payment credential is not a script hash")]
	NotScriptHash,
	#[error("Could not extract network_id from mapping_validator_address")]
	NetworkIdError,
	#[error("Block not found for tip hash: {0}")]
	TipBlockNotFound(String),
	#[error("Invalid hex in block hash or tx hash: {0}")]
	HexDecodeError(#[from] hex::FromHexError),
}

// ── Datum decoding (same logic as db-sync impl) ────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum RegistrationDatumDecodeError {
	#[error("Cardano credential not bytes")]
	CredentialNotBytes,
	#[error("Cardano credential has unknown tag: {0}")]
	CredentialUnknownTag(u64),
	#[error("Ed25519 key hash bytes are invalid")]
	InvalidKeyHash,
	#[error("Script hash bytes are invalid")]
	InvalidScriptHash,
	#[error("Dust public key is not bytes")]
	DustKeyNotBytes,
	#[error("Dust public key has invalid length: {0}")]
	DustKeyInvalidLength(usize),
}

fn decode_registration_datum(
	datum: ConstrPlutusData,
) -> Result<(Credential, DustPublicKeyBytes), RegistrationDatumDecodeError> {
	let list: Vec<PlutusData> = datum.data().into_iter().cloned().collect();

	let Some(cardano_credential) = list.first().and_then(|d| d.as_constr_plutus_data()) else {
		return Err(RegistrationDatumDecodeError::CredentialNotBytes);
	};

	let credential = match u64::from(cardano_credential.alternative()) {
		0 => cardano_credential
			.data()
			.into_iter()
			.next()
			.and_then(|d| d.as_bytes())
			.and_then(|b| Ed25519KeyHash::from_bytes(b).ok())
			.map(|h| Credential::from_keyhash(&h))
			.ok_or(RegistrationDatumDecodeError::InvalidKeyHash)?,
		1 => cardano_credential
			.data()
			.into_iter()
			.next()
			.and_then(|d| d.as_bytes())
			.and_then(|b| ScriptHash::from_bytes(b).ok())
			.map(|h| Credential::from_scripthash(&h))
			.ok_or(RegistrationDatumDecodeError::InvalidScriptHash)?,
		tag => return Err(RegistrationDatumDecodeError::CredentialUnknownTag(tag)),
	};

	let Some(dust_bytes) = list.get(1).and_then(|d| d.as_bytes()) else {
		return Err(RegistrationDatumDecodeError::DustKeyNotBytes);
	};
	let len = dust_bytes.len();
	let dust_public_key = DustPublicKeyBytes::try_from(dust_bytes)
		.map_err(|_| RegistrationDatumDecodeError::DustKeyInvalidLength(len))?;

	Ok((credential, dust_public_key))
}

// ── Amount helpers ─────────────────────────────────────────────────────────────

fn has_asset(amounts: &[Amount], subject: &str) -> bool {
	amounts.iter().any(|a| a.unit == subject)
}

fn asset_quantity(amounts: &[Amount], subject: &str) -> Option<u128> {
	amounts.iter().find(|a| a.unit == subject).and_then(|a| a.quantity_u128())
}

fn hex_to_32bytes(hex_str: &str) -> Result<[u8; 32], hex::FromHexError> {
	let bytes = hex::decode(hex_str)?;
	bytes
		.try_into()
		.map_err(|_| hex::FromHexError::InvalidStringLength)
}

// ── Trait implementation ───────────────────────────────────────────────────────

#[async_trait::async_trait]
impl MidnightCNightObservationDataSource for BlockfrostCNightDataSource {
	async fn get_utxos_up_to_capacity(
		&self,
		config: &CNightAddresses,
		start_position: &CardanoPosition,
		current_tip: McBlockHash,
		tx_capacity: usize,
	) -> Result<ObservedUtxos, Box<dyn std::error::Error + Send + Sync>> {
		// ── 1. Resolve the tip block to build the `end` CardanoPosition ───────
		let tip_hex = hex::encode(current_tip.0);
		let tip_block = self
			.client
			.block(&tip_hex)
			.await
			.map_err(|e| format!("Failed to fetch tip block {tip_hex}: {e}"))?;

		// Mirror the db-sync impl: end.tx_index_in_block = tx_count + 1
		let end = CardanoPosition {
			block_hash: current_tip.clone(),
			block_number: tip_block.height as u32,
			block_timestamp: TimestampUnixMillis(tip_block.time as i64 * 1000),
			tx_index_in_block: (tip_block.tx_count as u32).saturating_add(1),
		};

		// ── 2. Parse the mapping validator address ────────────────────────────
		let mapping_validator_addr =
			Address::from_bech32(&config.mapping_validator_address).map_err(|e| {
				CNightBlockfrostError::InvalidAddress(format!(
					"{}: {e:?}",
					config.mapping_validator_address
				))
			})?;

		let cardano_network = mapping_validator_addr
			.network_id()
			.map_err(|_| CNightBlockfrostError::NetworkIdError)?;

		let mapping_validator_policy_id = EnterpriseAddress::from_address(&mapping_validator_addr)
			.ok_or(CNightBlockfrostError::NotEnterpriseAddress)?
			.payment_cred()
			.to_scripthash()
			.ok_or(CNightBlockfrostError::NotScriptHash)?;

		// ── 3. Build Blockfrost asset subjects ────────────────────────────────
		// Auth token subject = mapping validator policy hex + auth token name hex
		let auth_subject = format!(
			"{}{}",
			hex::encode(mapping_validator_policy_id.to_bytes()),
			hex::encode(config.auth_token_asset_name.as_bytes()),
		);
		// cNIGHT subject = cNIGHT policy hex + cNIGHT asset name hex
		let cnight_subject = format!(
			"{}{}",
			hex::encode(config.cnight_policy_id),
			hex::encode(config.cnight_asset_name.as_bytes()),
		);

		// ── 4. Build Blockfrost block-range filters ───────────────────────────
		// `from` is inclusive: block_number:tx_index_in_block
		let from =
			format!("{}:{}", start_position.block_number, start_position.tx_index_in_block);
		let to = format!("{}", tip_block.height);

		// ── 5. Fetch address and asset transactions in parallel ───────────────
		let (addr_txs, asset_txs) = tokio::try_join!(
			self.client
				.all_address_transactions(&config.mapping_validator_address, &from, &to),
			self.client.all_asset_transactions(&cnight_subject, &from, &to),
		)?;

		// ── 6. Build a unified map: tx_hash → (block_height, tx_index, block_time, flags) ──
		#[derive(Clone)]
		struct TxInfo {
			block_height: i32,
			tx_index: i32,
			block_time: i32,
			from_addr_query: bool,
			from_asset_query: bool,
		}

		let mut tx_map: HashMap<String, TxInfo> = HashMap::new();
		for tx in &addr_txs {
			tx_map
				.entry(tx.tx_hash.clone())
				.and_modify(|e| e.from_addr_query = true)
				.or_insert_with(|| TxInfo {
					block_height: tx.block_height,
					tx_index: tx.tx_index,
					block_time: tx.block_time,
					from_addr_query: true,
					from_asset_query: false,
				});
		}
		for tx in &asset_txs {
			tx_map
				.entry(tx.tx_hash.clone())
				.and_modify(|e| e.from_asset_query = true)
				.or_insert_with(|| TxInfo {
					block_height: tx.block_height,
					tx_index: tx.tx_index,
					block_time: tx.block_time,
					from_addr_query: false,
					from_asset_query: true,
				});
		}

		// Client-side sub-block precision filter: exclude txs before start_position
		tx_map.retain(|_, info| {
			info.block_height > start_position.block_number as i32
				|| (info.block_height == start_position.block_number as i32
					&& info.tx_index >= start_position.tx_index_in_block as i32)
		});

		// ── 7. Fetch block hashes for each unique block height ───────────────
		let unique_heights: HashSet<i32> =
			tx_map.values().map(|info| info.block_height).collect();
		let mut block_hash_map: HashMap<i32, [u8; 32]> =
			HashMap::with_capacity(unique_heights.len());
		for height in unique_heights {
			let blk = self.client.block(&height.to_string()).await?;
			let hash_bytes = hex_to_32bytes(&blk.hash)?;
			block_hash_map.insert(height, hash_bytes);
		}

		// ── 8. Fetch UTxO details for each unique transaction ─────────────────
		let tx_hashes: Vec<String> = tx_map.keys().cloned().collect();
		let mut tx_utxos_map: HashMap<String, TxUtxos> =
			HashMap::with_capacity(tx_hashes.len());
		for hash in &tx_hashes {
			let utxos = self.client.tx_utxos(hash).await?;
			tx_utxos_map.insert(hash.clone(), utxos);
		}

		// ── 9. Classify each tx's inputs/outputs into ObservedUtxo entries ────
		let mut utxos: Vec<ObservedUtxo> = Vec::new();

		for (tx_hash_str, info) in &tx_map {
			let Some(utxo_data) = tx_utxos_map.get(tx_hash_str) else { continue };
			let Some(&block_hash_bytes) = block_hash_map.get(&info.block_height) else {
				continue
			};

			let tx_hash_bytes = match hex_to_32bytes(tx_hash_str) {
				Ok(b) => b,
				Err(e) => {
					log::error!("Invalid tx hash {tx_hash_str}: {e}");
					continue;
				},
			};

			let tx_position = CardanoPosition {
				block_hash: McBlockHash(block_hash_bytes),
				block_number: info.block_height as u32,
				block_timestamp: TimestampUnixMillis(info.block_time as i64 * 1000),
				tx_index_in_block: info.tx_index as u32,
			};

			// ── Registration and deregistration (address-based) ───────────────
			if info.from_addr_query {
				for output in &utxo_data.outputs {
					if output.address != config.mapping_validator_address {
						continue;
					}
					if !has_asset(&output.amount, &auth_subject) {
						continue;
					}
					let datum = match self
						.resolve_datum(&output.inline_datum, &output.data_hash)
						.await
					{
						Ok(Some(d)) => d,
						Ok(None) => {
							log::error!(
								"No datum for registration output in tx {tx_hash_str}"
							);
							continue;
						},
						Err(e) => {
							log::error!(
								"Datum resolve error for registration in {tx_hash_str}: {e}"
							);
							continue;
						},
					};
					let Some(constr) = datum.as_constr_plutus_data() else {
						log::error!("Registration datum not Constr in {tx_hash_str}");
						continue;
					};
					let (credential, dust_public_key) =
						match decode_registration_datum(constr) {
							Ok(pair) => pair,
							Err(e) => {
								log::error!(
									"Failed to decode registration datum in {tx_hash_str}: {e}"
								);
								continue;
							},
						};
					let reward_address = RewardAddress::new(cardano_network, &credential);
					let cardano_address: [u8; 29] =
						reward_address.to_address().to_bytes().try_into().unwrap();

					utxos.push(ObservedUtxo {
						header: ObservedUtxoHeader {
							tx_position: tx_position.clone(),
							tx_hash: McTxHash(tx_hash_bytes),
							utxo_tx_hash: McTxHash(tx_hash_bytes),
							utxo_index: UtxoIndexInTx(output.output_index as u16),
						},
						data: ObservedUtxoData::Registration(RegistrationData {
							cardano_reward_address: CardanoRewardAddressBytes(
								cardano_address,
							),
							dust_public_key,
						}),
					});
				}

				for input in &utxo_data.inputs {
					let Some(ref input_addr) = input.address else { continue };
					if input_addr != &config.mapping_validator_address {
						continue;
					}
					if !has_asset(&input.amount, &auth_subject) {
						continue;
					}
					let datum = match self
						.resolve_datum(&input.inline_datum, &input.data_hash)
						.await
					{
						Ok(Some(d)) => d,
						Ok(None) => {
							log::error!(
								"No datum for deregistration input in tx {tx_hash_str}"
							);
							continue;
						},
						Err(e) => {
							log::error!(
								"Datum resolve error for deregistration in {tx_hash_str}: {e}"
							);
							continue;
						},
					};
					let Some(constr) = datum.as_constr_plutus_data() else {
						log::error!("Deregistration datum not Constr in {tx_hash_str}");
						continue;
					};
					let (credential, dust_public_key) =
						match decode_registration_datum(constr) {
							Ok(pair) => pair,
							Err(e) => {
								log::error!(
									"Failed to decode deregistration datum in {tx_hash_str}: {e}"
								);
								continue;
							},
						};
					let reward_address = RewardAddress::new(cardano_network, &credential);
					let cardano_address: [u8; 29] =
						reward_address.to_address().to_bytes().try_into().unwrap();

					let utxo_tx_bytes = match hex_to_32bytes(&input.tx_hash) {
						Ok(b) => b,
						Err(e) => {
							log::error!(
								"Invalid utxo_tx_hash {} in {tx_hash_str}: {e}",
								input.tx_hash
							);
							continue;
						},
					};

					utxos.push(ObservedUtxo {
						header: ObservedUtxoHeader {
							tx_position: tx_position.clone(),
							tx_hash: McTxHash(tx_hash_bytes),
							utxo_tx_hash: McTxHash(utxo_tx_bytes),
							utxo_index: UtxoIndexInTx(input.output_index as u16),
						},
						data: ObservedUtxoData::Deregistration(DeregistrationData {
							cardano_reward_address: CardanoRewardAddressBytes(
								cardano_address,
							),
							dust_public_key,
						}),
					});
				}
			}

			// ── Asset create and spend (asset-based) ──────────────────────────
			if info.from_asset_query {
				for output in &utxo_data.outputs {
					let Some(quantity) = asset_quantity(&output.amount, &cnight_subject)
					else {
						continue;
					};
					let Some(cardano_addr) =
						Address::from_bech32(&output.address).ok()
					else {
						log::error!(
							"Invalid holder address {} in {tx_hash_str}",
							output.address
						);
						continue;
					};
					let Some(base_addr) = BaseAddress::from_address(&cardano_addr) else {
						log::error!(
							"Asset create holder {} is not a BaseAddress in {tx_hash_str}",
							output.address
						);
						continue;
					};
					let reward_addr =
						RewardAddress::new(cardano_network, &base_addr.stake_cred());
					let owner: [u8; 29] =
						reward_addr.to_address().to_bytes().try_into().unwrap();

					utxos.push(ObservedUtxo {
						header: ObservedUtxoHeader {
							tx_position: tx_position.clone(),
							tx_hash: McTxHash(tx_hash_bytes),
							utxo_tx_hash: McTxHash(tx_hash_bytes),
							utxo_index: UtxoIndexInTx(output.output_index as u16),
						},
						data: ObservedUtxoData::AssetCreate(CreateData {
							value: quantity,
							owner: CardanoRewardAddressBytes(owner),
							utxo_tx_hash: McTxHash(tx_hash_bytes),
							utxo_tx_index: output.output_index as u16,
						}),
					});
				}

				for input in &utxo_data.inputs {
					let Some(quantity) =
						asset_quantity(&input.amount, &cnight_subject)
					else {
						continue;
					};
					let Some(ref addr_str) = input.address else { continue };
					let Some(cardano_addr) = Address::from_bech32(addr_str).ok() else {
						log::error!(
							"Invalid holder address {addr_str} in {tx_hash_str}"
						);
						continue;
					};
					let Some(base_addr) = BaseAddress::from_address(&cardano_addr) else {
						log::error!(
							"Asset spend holder {addr_str} is not a BaseAddress in {tx_hash_str}"
						);
						continue;
					};
					let reward_addr =
						RewardAddress::new(cardano_network, &base_addr.stake_cred());
					let owner: [u8; 29] =
						reward_addr.to_address().to_bytes().try_into().unwrap();

					let utxo_tx_bytes = match hex_to_32bytes(&input.tx_hash) {
						Ok(b) => b,
						Err(e) => {
							log::error!(
								"Invalid utxo_tx_hash {} in {tx_hash_str}: {e}",
								input.tx_hash
							);
							continue;
						},
					};

					utxos.push(ObservedUtxo {
						header: ObservedUtxoHeader {
							tx_position: tx_position.clone(),
							tx_hash: McTxHash(tx_hash_bytes),
							utxo_tx_hash: McTxHash(utxo_tx_bytes),
							utxo_index: UtxoIndexInTx(input.output_index as u16),
						},
						data: ObservedUtxoData::AssetSpend(SpendData {
							value: quantity,
							owner: CardanoRewardAddressBytes(owner),
							utxo_tx_hash: McTxHash(utxo_tx_bytes),
							utxo_tx_index: input.output_index as u16,
							spending_tx_hash: McTxHash(tx_hash_bytes),
						}),
					});
				}
			}
		}

		// ── 10. Sort, truncate to tx_capacity, advance cursor ─────────────────
		utxos.sort();

		let mut truncated: Vec<ObservedUtxo> = Vec::new();
		let mut num_txs: usize = 0;
		let mut cur_pos: Option<CardanoPosition> = None;
		for utxo in utxos {
			if cur_pos.as_ref().is_none_or(|p| p < &utxo.header.tx_position) {
				num_txs += 1;
				cur_pos = Some(utxo.header.tx_position.clone());
			}
			if num_txs == tx_capacity {
				break;
			}
			truncated.push(utxo);
		}

		if num_txs < tx_capacity {
			Ok(ObservedUtxos { start: start_position.clone(), end, utxos: truncated })
		} else {
			let new_end = truncated
				.last()
				.map_or(start_position.clone(), |u| u.header.tx_position.clone())
				.increment();
			Ok(ObservedUtxos { start: start_position.clone(), end: new_end, utxos: truncated })
		}
	}
}
