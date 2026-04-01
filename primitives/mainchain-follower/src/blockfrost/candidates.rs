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

use crate::blockfrost::client::BlockfrostClient;
use crate::blockfrost::types::Amount;
use async_trait::async_trait;
use authority_selection_inherents::*;
use partner_chains_plutus_data::registered_candidates::RegisterValidatorDatum;
use partner_chains_plutus_data::permissioned_candidates::PermissionedCandidateDatums;
use sidechain_domain::*;
use std::collections::HashMap;
use cardano_serialization_lib::PlutusData;
use itertools::Itertools;
use futures::stream::{self, StreamExt};

pub struct BlockfrostCandidatesDataSource {
	client: BlockfrostClient,
}

impl BlockfrostCandidatesDataSource {
	pub fn new(client: BlockfrostClient) -> Self {
		Self { client }
	}

	fn get_epoch_of_data_storage(
		&self,
		epoch_of_data_usage: McEpochNumber,
	) -> Result<McEpochNumber, Box<dyn std::error::Error + Send + Sync>> {
		offset_data_epoch(&epoch_of_data_usage).map_err(|offset| {
			format!("Minimum supported epoch of data usage is {offset}, but {} was provided",
				epoch_of_data_usage.0
			).into()
		})
	}

	async fn get_last_block_height_for_epoch(
		&self,
		epoch: u32,
	) -> Result<Option<u32>, Box<dyn std::error::Error + Send + Sync>> {
		let next_epoch_params = self.client.epoch_parameters(epoch + 1).await;
		let latest_block = self.client.block_latest().await?;
		
		if (latest_block.height as u32) == 0 {
			return Ok(None);
		}

		match next_epoch_params {
			Ok(_) => {
				let mut low = 0u32;
				let mut high = latest_block.height as u32;
				let mut last_of_epoch = 0u32;
				
				while low <= high {
					let mid = (low + high) / 2;
					if mid == 0 { 
						low = 1;
						continue;
					}
					let b = self.client.block(&mid.to_string()).await?;
					let b_epoch = self.get_block_epoch(&b).await?;
					
					if b_epoch <= epoch {
						last_of_epoch = mid;
						low = mid + 1;
					} else {
						high = mid - 1;
					}
				}
				if last_of_epoch == 0 {
					Ok(None)
				} else {
					Ok(Some(last_of_epoch))
				}
			},
			Err(_) => {
				let latest_epoch = self.get_block_epoch(&latest_block).await?;
				if latest_epoch <= epoch {
					Ok(Some(latest_block.height as u32))
				} else {
					Ok(None)
				}
			}
		}
	}

	async fn get_block_epoch(&self, block: &crate::blockfrost::types::Block) -> Result<u32, Box<dyn std::error::Error + Send + Sync>> {
		if let Some(epoch) = block.epoch {
			Ok(epoch as u32)
		} else {
			Ok(0)
		}
	}

	async fn get_utxos_at_block(
		&self,
		address: &str,
		block_height: u32,
	) -> Result<Vec<ReconstructedUtxo>, Box<dyn std::error::Error + Send + Sync>> {
		let txs = self.client.all_address_transactions_to(address, block_height).await?;
		let mut utxos: HashMap<(String, u32), ReconstructedUtxo> = HashMap::new();
		
		let mut details_stream = stream::iter(txs)
			.map(|tx| {
				let client = self.client.clone();
				let tx_hash = tx.tx_hash.clone();
				async move {
					let details = client.tx_utxos(&tx_hash).await?;
					Ok::<_, Box<dyn std::error::Error + Send + Sync>>((tx_hash, details, tx.block_height, tx.block_time))
				}
			})
			.buffer_unordered(10);

		while let Some(res) = details_stream.next().await {
			let (tx_hash, details, height, time) = res?;
			for input in details.inputs {
				if let Some(ref addr) = input.address
					&& addr == address {
						utxos.remove(&(input.tx_hash, input.output_index));
					}
			}
			for output in details.outputs {
				if output.address == address {
					utxos.insert((tx_hash.clone(), output.output_index), ReconstructedUtxo {
						tx_hash: tx_hash.clone(),
						output_index: output.output_index,
						amount: output.amount,
						data_hash: output.data_hash,
						inline_datum: output.inline_datum,
						block_height: height as u32,
						block_time: time as u64,
					});
				}
			}
		}
		
		Ok(utxos.into_values().collect())
	}

	async fn resolve_datum(&self, datum_hash: &str) -> Result<Option<Vec<u8>>, Box<dyn std::error::Error + Send + Sync>> {
		if let Some(cbor) = self.client.datum_cbor(datum_hash).await? {
			Ok(Some(hex::decode(cbor.cbor)?))
		} else {
			Ok(None)
		}
	}
}

struct ReconstructedUtxo {
	tx_hash: String,
	output_index: u32,
	amount: Vec<Amount>,
	data_hash: Option<String>,
	inline_datum: Option<String>,
	block_height: u32,
	block_time: u64,
}

#[async_trait]
impl AuthoritySelectionDataSource for BlockfrostCandidatesDataSource {
	async fn get_ariadne_parameters(
		&self,
		epoch: McEpochNumber,
		_d_parameter_policy: PolicyId,
		permissioned_candidates_policy: PolicyId,
	) -> Result<AriadneParameters, Box<dyn std::error::Error + Send + Sync>> {
		let storage_epoch = self.get_epoch_of_data_storage(epoch)?;
		let block_height = self.get_last_block_height_for_epoch(storage_epoch.0).await?
			.ok_or("No blocks found for epoch")?;
			
		let policy_hex = hex::encode(permissioned_candidates_policy.0);
		let addresses = self.client.all_asset_addresses(&policy_hex).await?;
		
		let mut permissioned_candidates = None;
		
		for addr_entry in addresses {
			let utxos = self.get_utxos_at_block(&addr_entry.address, block_height).await?;
			for utxo in utxos {
				if utxo.amount.iter().any(|a| a.unit.starts_with(&policy_hex)) {
					let datum_bytes = if let Some(inline) = utxo.inline_datum {
						hex::decode(inline)?
					} else if let Some(hash) = utxo.data_hash {
						self.resolve_datum(&hash).await?.ok_or("Datum not found")?
					} else {
						continue;
					};
					
					let plutus_data = match PlutusData::from_bytes(datum_bytes) {
						Ok(d) => d,
						Err(e) => {
							log::warn!("Skipping UTxO {}: failed to decode PlutusData: {:?}", utxo.tx_hash, e);
							continue;
						},
					};
					let datums = match PermissionedCandidateDatums::try_from(plutus_data) {
						Ok(d) => d,
						Err(e) => {
							log::warn!("Skipping UTxO {}: unrecognised PermissionedCandidateDatums schema: {:?}", utxo.tx_hash, e);
							continue;
						},
					};
					permissioned_candidates = Some(datums.into());
					break;
				}
			}
			if permissioned_candidates.is_some() { break; }
		}

		Ok(AriadneParameters {
			d_parameter: DParameter { num_permissioned_candidates: 0, num_registered_candidates: 0 },
			permissioned_candidates,
		})
	}

	async fn get_candidates(
		&self,
		epoch: McEpochNumber,
		committee_candidate_address: MainchainAddress,
	) -> Result<Vec<CandidateRegistrations>, Box<dyn std::error::Error + Send + Sync>> {
		log::info!("Fetching candidates for epoch {} from Blockfrost/Dolos", epoch.0);
		let storage_epoch = self.get_epoch_of_data_storage(epoch)?;
		let block_height = self.get_last_block_height_for_epoch(storage_epoch.0).await?
			.ok_or("No blocks found for epoch")?;
			
		let address = committee_candidate_address.to_string();
		let active_utxos = self.get_utxos_at_block(&address, block_height).await?;
		
		let mut registered_candidates = vec![];
		for utxo in active_utxos {
			let datum_bytes = if let Some(inline) = utxo.inline_datum {
				hex::decode(inline)?
			} else if let Some(hash) = utxo.data_hash {
				self.resolve_datum(&hash).await?.ok_or("Datum not found")?
			} else {
				continue;
			};
			
			let plutus_data = match PlutusData::from_bytes(datum_bytes) {
				Ok(d) => d,
				Err(e) => {
					log::warn!("Skipping UTxO {}: failed to decode PlutusData: {:?}", utxo.tx_hash, e);
					continue;
				},
			};
			let datum = match RegisterValidatorDatum::try_from(plutus_data) {
				Ok(d) => d,
				Err(e) => {
					log::warn!("Skipping UTxO {}: unrecognised RegisterValidatorDatum schema: {:?}", utxo.tx_hash, e);
					continue;
				},
			};

			let utxo_id = UtxoId {
				tx_hash: McTxHash(hex::decode(&utxo.tx_hash)?.try_into().map_err(|_| "Invalid tx hash")?),
				index: UtxoIndex(utxo.output_index as u16),
			};
			let utxo_info = UtxoInfo {
				utxo_id,
				epoch_number: storage_epoch,
				block_number: McBlockNumber(utxo.block_height),
				slot_number: McSlotNumber(0), // Placeholder: Blockfrost address/transactions doesn't return slot
				tx_index_within_block: McTxIndexInBlock(0), // Placeholder
			};

			let (stake_pool_pub_key, mainchain_signature, sidechain_pub_key, sidechain_signature, keys) = match datum {
				RegisterValidatorDatum::V0 { 
					stake_ownership, sidechain_pub_key, sidechain_signature, aura_pub_key, grandpa_pub_key, .. 
				} => (
					stake_ownership.pub_key,
					stake_ownership.signature,
					sidechain_pub_key,
					sidechain_signature,
					CandidateKeys(vec![aura_pub_key.into(), grandpa_pub_key.into()]),
				),
				RegisterValidatorDatum::V1 { 
					stake_ownership, sidechain_pub_key, sidechain_signature, keys, .. 
				} => (
					stake_ownership.pub_key,
					stake_ownership.signature,
					sidechain_pub_key,
					sidechain_signature,
					keys,
				),
			};
			
			registered_candidates.push((
				stake_pool_pub_key,
				mainchain_signature,
				sidechain_pub_key,
				sidechain_signature,
				keys,
				utxo_info,
			));
		}
		
		let stakes = self.client.epoch_stakes(storage_epoch.0).await?;
		let mut stake_map = HashMap::new();
		for s in stakes {
			let (_, pool_hash_bytes) = bech32::decode(&s.pool_id)?;
			let stake: u64 = s.active_stake.parse()?;
			stake_map.insert(
				MainchainKeyHash(pool_hash_bytes.try_into().map_err(|_| "Invalid pool hash length")?),
				StakeDelegation(stake),
			);
		}
		
		let mut result = vec![];
		let grouped = registered_candidates.into_iter().into_group_map_by(|c| c.0.clone());
		
		for (stake_pool_pub_key, registrations) in grouped {
			let stake_key_hash = MainchainKeyHash::from_vkey(&stake_pool_pub_key.0);
			let stake_delegation = stake_map.get(&stake_key_hash).cloned();
			
			result.push(CandidateRegistrations {
				stake_pool_public_key: stake_pool_pub_key,
				stake_delegation,
				registrations: registrations.into_iter().map(|(_, ms, spk, ss, keys, utxo_info)| {
					RegistrationData {
						registration_utxo: utxo_info.utxo_id,
						sidechain_pub_key: spk.clone(),
						sidechain_signature: ss.clone(),
						cross_chain_pub_key: CrossChainPublicKey(spk.0.clone()),
						cross_chain_signature: CrossChainSignature(ss.0.clone()),
						mainchain_signature: ms,
						keys,
						tx_inputs: vec![], // Placeholder: would need full tx input tracking
						utxo_info,
					}
				}).collect(),
			});
		}
		
		Ok(result)
	}

	async fn get_epoch_nonce(&self, epoch: McEpochNumber) -> Result<Option<EpochNonce>, Box<dyn std::error::Error + Send + Sync>> {
		let storage_epoch = self.get_epoch_of_data_storage(epoch)?;
		let params = self.client.epoch_parameters(storage_epoch.0).await?;
		Ok(Some(EpochNonce(hex::decode(params.nonce)?)))
	}

	async fn data_epoch(&self, for_epoch: McEpochNumber) -> Result<McEpochNumber, Box<dyn std::error::Error + Send + Sync>> {
		self.get_epoch_of_data_storage(for_epoch)
	}
}
