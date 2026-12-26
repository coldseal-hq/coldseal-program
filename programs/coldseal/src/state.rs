use crate::errors::ColdError;
use crate::math::*;
use anchor_lang::prelude::*;

pub const MAX_MARKETS: usize = 3;
pub const MAX_KEEPERS: usize = 3;
/// A price older than this many slots cannot be used (about one minute).
pub const MAX_ORACLE_AGE_SLOTS: u64 = 150;
/// A revealed order not settled this long after the reveal window is cancelled.
pub const SETTLE_EXPIRY_SLOTS: u64 = 600;
pub const FUNDING_INTERVAL: i64 = 3600;
/// Hourly funding rate at full imbalance, and its cap (6 decimals: 100 = 0.01%).
pub const FUNDING_K: i64 = 100;
pub const FUNDING_CAP: i64 = 500;
pub const LIQ_FEE_BPS: u16 = 100;

#[account]
#[derive(InitSpace)]
pub struct Config {
    pub admin: Pubkey,
    pub oracle_authority: Pubkey,
    pub keepers: [Pubkey; MAX_KEEPERS],
    pub mint: Pubkey,
    pub bond: u64,
    pub paused: bool,
    pub bump: u8,
}

impl Config {
    pub fn is_keeper(&self, k: &Pubkey) -> bool {
        *k == self.admin || self.keepers.contains(k)
    }
}

/// Aggregate unrealized trader PnL of one market, per side.
#[derive(AnchorSerialize, AnchorDeserialize, InitSpace, Clone, Copy, Default)]
pub struct Book {
    pub long_pnl: i64,
    pub short_pnl: i64,
}

/// The token account holds exactly: pool + insurance + bonds + collateral + margin.
#[account]
#[derive(InitSpace)]
pub struct Vault {
    pub token_account: Pubkey,
    pub pool: u64,
    pub total_shares: u64,
    pub insurance: u64,
    pub bonds: u64,
    pub collateral: u64,
    pub margin: u64,
    /// Profit requested and profit actually paid, to show the haircut ratio.
    pub profit_owed: u64,
    pub profit_paid: u64,
    pub books: [Book; MAX_MARKETS],
    pub bump: u8,
}

impl Vault {
    /// Profit owed to winning sides at current oracle prices.
    pub fn owed(&self) -> u64 {
        self.books.iter().fold(0u64, |s, b| {
            s.saturating_add(b.long_pnl.max(0) as u64)
                .saturating_add(b.short_pnl.max(0) as u64)
        })
    }

    /// Net unrealized PnL of all traders.
    pub fn net_pnl(&self) -> i128 {
        self.books
            .iter()
            .map(|b| b.long_pnl as i128 + b.short_pnl as i128)
            .sum()
    }

    pub fn available(&self) -> u64 {
        self.pool.saturating_add(self.insurance)
    }

    /// Pays a profit under the haircut rule: if the vault cannot cover all
    /// winners, each gets the same available / owed share. Returns the payment.
    pub fn pay_profit(&mut self, profit: u64) -> Result<u64> {
        let available = self.available();
        let owed = self.owed().max(profit);
        let paid = if available >= owed {
            profit
        } else {
            mul_div(profit, available, owed)?
        };
        let from_pool = paid.min(self.pool);
        self.pool -= from_pool;
        self.insurance = sub(self.insurance, paid - from_pool)?;
        self.profit_owed = self.profit_owed.saturating_add(profit);
        self.profit_paid = self.profit_paid.saturating_add(paid);
        Ok(paid)
    }
}

#[account]
#[derive(InitSpace)]
pub struct Market {
    pub id: u8,
    pub symbol: [u8; 12],
    pub price: u64,
    pub publish_time: i64,
    pub oracle_slot: u64,
    pub max_leverage: u8,
    pub maintenance_bps: u16,
    pub taker_fee_bps: u16,
    pub funding_index: i64,
    pub funding_rate: i64,
    pub last_funding: i64,
    pub long_size: u64,
    pub long_notional: u64,
    pub short_size: u64,
    pub short_notional: u64,
    pub oi_cap: u64,
    pub batch_slots: u64,
    pub reveal_slots: u64,
    pub genesis_slot: u64,
    pub bump: u8,
}

impl Market {
    pub fn batch_at(&self, slot: u64) -> u64 {
        slot.saturating_sub(self.genesis_slot) / self.batch_slots
    }

    /// First slot after the batch closes (start of the reveal window).
    pub fn close_slot(&self, batch_id: u64) -> Result<u64> {
        batch_id
            .checked_add(1)
            .and_then(|b| b.checked_mul(self.batch_slots))
            .and_then(|s| s.checked_add(self.genesis_slot))
            .ok_or(error!(ColdError::Math))
    }

    pub fn require_fresh(&self, slot: u64) -> Result<()> {
        require!(
            self.price > 0 && slot.saturating_sub(self.oracle_slot) <= MAX_ORACLE_AGE_SLOTS,
            ColdError::StaleOracle
        );
        Ok(())
    }

    pub fn book(&self) -> Result<Book> {
        let long_value = notional(self.long_size, self.price)? as i128;
        let short_value = notional(self.short_size, self.price)? as i128;
        Ok(Book {
            long_pnl: to_i64(long_value - self.long_notional as i128)?,
            short_pnl: to_i64(self.short_notional as i128 - short_value)?,
        })
    }

    pub fn add_oi(&mut self, side: u8, size: u64, cost: u64) -> Result<()> {
        if side == 0 {
            self.long_size = add(self.long_size, size)?;
            self.long_notional = add(self.long_notional, cost)?;
        } else {
            self.short_size = add(self.short_size, size)?;
            self.short_notional = add(self.short_notional, cost)?;
        }
        Ok(())
    }

    pub fn remove_oi(&mut self, side: u8, size: u64, cost: u64) -> Result<()> {
        if side == 0 {
            self.long_size = sub(self.long_size, size)?;
            self.long_notional = sub(self.long_notional, cost)?;
        } else {
            self.short_size = sub(self.short_size, size)?;
            self.short_notional = sub(self.short_notional, cost)?;
        }
        Ok(())
    }
}

#[derive(AnchorSerialize, AnchorDeserialize, InitSpace, Clone, Copy, Default)]
pub struct Position {
    /// 0 = long, 1 = short. Empty when size is 0.
    pub side: u8,
    pub size: u64,
    /// Quote value at entry; entry price = entry_notional / size.
    pub entry_notional: u64,
    pub funding_index: i64,
    pub margin: u64,
}

impl Position {
    fn sign(&self) -> i128 {
        if self.side == 0 {
            1
        } else {
            -1
        }
    }

    /// Price PnL at `price` for the whole position.
    pub fn pnl(&self, price: u64) -> Result<i128> {
        Ok(self.sign() * (notional(self.size, price)? as i128 - self.entry_notional as i128))
    }

    /// Funding the position owes (negative: it receives).
    pub fn funding_due(&self, index: i64) -> i128 {
        self.sign() * (index as i128 - self.funding_index as i128) * self.size as i128 / ONE as i128
    }
}

#[account]
#[derive(InitSpace)]
pub struct UserAccount {
    pub owner: Pubkey,
    pub collateral: u64,
    pub positions: [Position; MAX_MARKETS],
    pub bump: u8,
}

#[account]
#[derive(InitSpace)]
pub struct Batch {
    pub market: Pubkey,
    pub batch_id: u64,
    pub commits: u32,
    pub processed: u32,
    pub clearing_price: u64,
    pub rent_payer: Pubkey,
    pub bump: u8,
}

#[account]
#[derive(InitSpace)]
pub struct Commitment {
    pub owner: Pubkey,
    pub market: Pubkey,
    pub batch_id: u64,
    pub hash: [u8; 32],
    pub bond: u64,
    pub revealed: bool,
    pub side: u8,
    pub size: u64,
    pub limit_price: u64,
    pub leverage: u8,
    pub reduce_only: bool,
    pub bump: u8,
}

#[account]
#[derive(InitSpace)]
pub struct LpPosition {
    pub owner: Pubkey,
    pub shares: u64,
    pub bump: u8,
}
