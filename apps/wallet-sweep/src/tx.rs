//! Ký giao dịch EIP-1559 bằng private key, trả về raw tx để gửi `eth_sendRawTransaction`.

use alloy_consensus::{SignableTransaction, TxEip1559, TxEnvelope};
use alloy_eips::eip2718::Encodable2718;
use alloy_primitives::{Address, Bytes, TxKind, U256};
use alloy_signer::SignerSync;
use alloy_signer_local::PrivateKeySigner;
use anyhow::Result;

pub struct TxParams {
    pub chain_id: u64,
    pub nonce: u64,
    pub gas_limit: u64,
    pub max_fee_per_gas: u128,
    pub max_priority_fee_per_gas: u128,
    pub to: Address,
    pub value: U256,
    pub input: Vec<u8>,
}

pub fn sign(signer: &PrivateKeySigner, p: TxParams) -> Result<Bytes> {
    let tx = TxEip1559 {
        chain_id: p.chain_id,
        nonce: p.nonce,
        gas_limit: p.gas_limit,
        max_fee_per_gas: p.max_fee_per_gas,
        max_priority_fee_per_gas: p.max_priority_fee_per_gas,
        to: TxKind::Call(p.to),
        value: p.value,
        access_list: Default::default(),
        input: p.input.into(),
    };
    let sig = signer.sign_hash_sync(&tx.signature_hash())?;
    let envelope: TxEnvelope = tx.into_signed(sig).into();
    Ok(envelope.encoded_2718().into())
}
