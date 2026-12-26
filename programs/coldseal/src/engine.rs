//! Position changes. Margin is isolated: a position can never lose more than its
//! own margin, so losses are never pushed to other traders.
use crate::errors::ColdError;
use crate::math::*;
use crate::state::*;
use anchor_lang::prelude::*;

pub struct Closed {
    pub pnl: i64,
    pub funding: i64,
    /// Profit actually paid after the haircut.
    pub paid: u64,
}

fn take_from_margin(vault: &mut Vault, pos: &mut Position, amount: u64) -> Result<u64> {
    let taken = amount.min(pos.margin);
    pos.margin -= taken;
    vault.margin = sub(vault.margin, taken)?;
    vault.pool = add(vault.pool, taken)?;
    Ok(taken)
}

/// Closes `qty` of the user's position in `market` at `price`.
pub fn close(
    vault: &mut Vault,
    market: &mut Market,
    user: &mut UserAccount,
    qty: u64,
    price: u64,
) -> Result<Closed> {
    let idx = market.id as usize;
    let mut pos = user.positions[idx];
    require!(pos.size > 0 && qty > 0 && qty <= pos.size, ColdError::NoPosition);

    let cost = mul_div(pos.entry_notional, qty, pos.size)?;
    let margin_part = mul_div(pos.margin, qty, pos.size)?;
    let part = Position {
        size: qty,
        entry_notional: cost,
        ..pos
    };
    let pnl = part.pnl(price)?;
    let funding = part.funding_due(market.funding_index);
    let net = pnl - funding;

    let mut paid = 0;
    let mut released = margin_part;
    if net < 0 {
        // A loss above the closed share also comes out of the remaining margin.
        let loss = take_from_margin(vault, &mut pos, to_u64((-net) as u128)?)?;
        released = margin_part.saturating_sub(loss);
    } else if net > 0 {
        paid = vault.pay_profit(to_u64(net as u128)?)?;
    }
    released = released.min(pos.margin);
    pos.margin -= released;
    vault.margin = sub(vault.margin, released)?;
    let credit = add(released, paid)?;
    user.collateral = add(user.collateral, credit)?;
    vault.collateral = add(vault.collateral, credit)?;

    market.remove_oi(pos.side, qty, cost)?;
    pos.size -= qty;
    pos.entry_notional -= cost;
    if pos.size == 0 {
        // Nothing left to protect: return any dust margin.
        user.collateral = add(user.collateral, pos.margin)?;
        vault.collateral = add(vault.collateral, pos.margin)?;
        vault.margin = sub(vault.margin, pos.margin)?;
        pos = Position::default();
    }
    user.positions[idx] = pos;
    vault.books[idx] = market.book()?;
    Ok(Closed {
        pnl: to_i64(pnl)?,
        funding: to_i64(funding)?,
        paid,
    })
}

/// Settles accrued funding into the position margin.
fn realize_funding(vault: &mut Vault, market: &Market, pos: &mut Position) -> Result<()> {
    let due = pos.funding_due(market.funding_index);
    if due > 0 {
        take_from_margin(vault, pos, to_u64(due as u128)?)?;
    } else if due < 0 {
        let paid = vault.pay_profit(to_u64((-due) as u128)?)?;
        pos.margin = add(pos.margin, paid)?;
        vault.margin = add(vault.margin, paid)?;
    }
    pos.funding_index = market.funding_index;
    Ok(())
}

pub struct Fill {
    pub size: u64,
    pub fee: u64,
    pub closed_pnl: i64,
}

fn charge_fee(vault: &mut Vault, user: &mut UserAccount, fee: u64) -> Result<u64> {
    let fee = fee.min(user.collateral);
    user.collateral -= fee;
    vault.collateral = sub(vault.collateral, fee)?;
    vault.pool = add(vault.pool, fee)?;
    Ok(fee)
}

/// Fills an order at the batch clearing price. Returns None when the order
/// cannot be filled; in that case nothing is changed.
#[allow(clippy::too_many_arguments)]
pub fn fill(
    vault: &mut Vault,
    market: &mut Market,
    user: &mut UserAccount,
    side: u8,
    size: u64,
    leverage: u8,
    reduce_only: bool,
    price: u64,
) -> Result<Option<Fill>> {
    let idx = market.id as usize;
    let current = user.positions[idx];
    let opposite = current.size > 0 && current.side != side;
    let close_qty = if opposite { size.min(current.size) } else { 0 };
    let mut open_qty = if reduce_only { 0 } else { size - close_qty };
    if close_qty == 0 && open_qty == 0 {
        return Ok(None);
    }

    let mut fee = 0;
    let mut closed_pnl = 0;
    if close_qty > 0 {
        closed_pnl = close(vault, market, user, close_qty, price)?.pnl;
        let due = bps(notional(close_qty, price)?, market.taker_fee_bps)?;
        fee = charge_fee(vault, user, due)?;
    }

    if open_qty > 0 {
        let cost = notional(open_qty, price)?;
        let margin = mul_div_up(cost, 1, leverage as u64)?;
        let open_fee = bps(cost, market.taker_fee_bps)?;
        let side_size = if side == 0 { market.long_size } else { market.short_size };
        let within_cap = notional(add(side_size, open_qty)?, price)? <= market.oi_cap;

        let pos = user.positions[idx];
        let equity = if pos.size > 0 {
            pos.margin as i128 + pos.pnl(price)? - pos.funding_due(market.funding_index)
        } else {
            0
        };
        let total = add(notional(pos.size, price)?, cost)?;
        let healthy = equity + margin as i128 >= (total / market.max_leverage as u64) as i128;

        if cost == 0 || !within_cap || !healthy || user.collateral < add(margin, open_fee)? {
            open_qty = 0;
        } else {
            let mut pos = user.positions[idx];
            if pos.size == 0 {
                pos = Position {
                    side,
                    funding_index: market.funding_index,
                    ..Position::default()
                };
            } else {
                realize_funding(vault, market, &mut pos)?;
            }
            user.collateral -= margin;
            vault.collateral = sub(vault.collateral, margin)?;
            vault.margin = add(vault.margin, margin)?;
            pos.margin = add(pos.margin, margin)?;
            pos.size = add(pos.size, open_qty)?;
            pos.entry_notional = add(pos.entry_notional, cost)?;
            user.positions[idx] = pos;
            market.add_oi(side, open_qty, cost)?;
            vault.books[idx] = market.book()?;
            fee = add(fee, charge_fee(vault, user, open_fee)?)?;
        }
    }

    if close_qty == 0 && open_qty == 0 {
        return Ok(None);
    }
    Ok(Some(Fill {
        size: close_qty + open_qty,
        fee,
        closed_pnl,
    }))
}
