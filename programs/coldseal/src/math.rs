//! Checked fixed-point math. Prices, sizes and token amounts all use 6 decimals.
use crate::errors::ColdError;
use anchor_lang::prelude::*;

pub const ONE: u128 = 1_000_000;
pub const BPS: u128 = 10_000;

pub fn to_u64(v: u128) -> Result<u64> {
    u64::try_from(v).map_err(|_| error!(ColdError::Math))
}

pub fn to_i64(v: i128) -> Result<i64> {
    i64::try_from(v).map_err(|_| error!(ColdError::Math))
}

pub fn add(a: u64, b: u64) -> Result<u64> {
    a.checked_add(b).ok_or(error!(ColdError::Math))
}

pub fn sub(a: u64, b: u64) -> Result<u64> {
    a.checked_sub(b).ok_or(error!(ColdError::Math))
}

/// a * b / c, rounded down.
pub fn mul_div(a: u64, b: u64, c: u64) -> Result<u64> {
    let p = (a as u128).checked_mul(b as u128).ok_or(error!(ColdError::Math))?;
    to_u64(p.checked_div(c as u128).ok_or(error!(ColdError::Math))?)
}

/// a * b / c, rounded up.
pub fn mul_div_up(a: u64, b: u64, c: u64) -> Result<u64> {
    require!(c > 0, ColdError::Math);
    let p = (a as u128).checked_mul(b as u128).ok_or(error!(ColdError::Math))?;
    to_u64(p.checked_add(c as u128 - 1).ok_or(error!(ColdError::Math))? / c as u128)
}

/// Quote value of `size` base units at `price`.
pub fn notional(size: u64, price: u64) -> Result<u64> {
    mul_div(size, price, ONE as u64)
}

pub fn bps(amount: u64, rate: u16) -> Result<u64> {
    mul_div_up(amount, rate as u64, BPS as u64)
}

/// Errors from the risk rules are arithmetic errors on chain.
pub fn risk(_: coldseal_percolator::RiskError) -> anchor_lang::error::Error {
    error!(ColdError::Math)
}
