//! Minimal SEP-40 / Reflector price oracle interface and test mock.

use soroban_sdk::{contractclient, contracttype, Address, Env, Symbol};

/// Reflector External (CEX/DEX) price oracle deployed on Stellar Testnet.
pub const REFLECTOR_TESTNET_ID: &str =
    "CCYOZJCOPG34LLQQ7N24YXBM7LL62R7ONMZ3G6WZAAYPB5OYKOMJRN63";

/// SEP-40 price record returned by Reflector.
#[contracttype]
#[derive(Debug, Clone, Eq, PartialEq, Ord, PartialOrd)]
pub struct PriceData {
    pub price: i128,
    pub timestamp: u64,
}

/// SEP-40 asset identifier matching the live Reflector contract spec.
#[contracttype]
#[derive(Debug, Clone, Eq, PartialEq, Ord, PartialOrd)]
pub enum Asset {
    Stellar(Address),
    Other(Symbol),
}

/// Subset of the Reflector SEP-40 interface consumed by Slash402.
#[contractclient(name = "ReflectorClient")]
pub trait ReflectorOracle {
    fn lastprice(env: Env, asset: Asset) -> Option<PriceData>;
    fn decimals(env: Env) -> u32;
}

#[cfg(test)]
pub use mock::{MockOracle, MockOracleClient};

#[cfg(test)]
pub mod mock {
    use super::{Asset, PriceData};
    use soroban_sdk::{contract, contractimpl, contracttype, Env};

    #[contracttype]
    #[derive(Clone)]
    enum MockKey {
        Price(Asset),
        Decimals,
    }

    #[contract]
    pub struct MockOracle;

    #[contractimpl]
    impl MockOracle {
        pub fn set_price(env: Env, asset: Asset, price: i128, timestamp: u64) {
            env.storage()
                .persistent()
                .set(&MockKey::Price(asset), &PriceData { price, timestamp });
        }

        pub fn set_decimals(env: Env, decimals: u32) {
            env.storage().instance().set(&MockKey::Decimals, &decimals);
        }

        pub fn lastprice(env: Env, asset: Asset) -> Option<PriceData> {
            env.storage().persistent().get(&MockKey::Price(asset))
        }

        pub fn decimals(env: Env) -> u32 {
            env.storage()
                .instance()
                .get(&MockKey::Decimals)
                .unwrap_or(14)
        }
    }
}
