//! ArisanOrbit — a rotating savings circle ("arisan") enforced by Soroban.
//!
//! Arisan is how tens of millions of people in Indonesia and across
//! Southeast Asia already save: a fixed group contributes the same amount
//! every round, and each round one member takes the whole pot, in rotation,
//! until everyone has had a turn. Today it runs on trust and a notebook —
//! the organizer holds the cash, members chase late payers in a group chat,
//! and there is no receipt anyone can verify.
//!
//! This contract replaces the notebook:
//! - The member list, contribution amount and payout order are fixed at
//!   creation and visible to everyone.
//! - Contributions move member -> contract; nobody (not even the admin)
//!   can touch the pot.
//! - The moment the last member of a round contributes, the contract pays
//!   the full pot to that round's recipient automatically.
//! - Every step emits an event, so any member can audit the circle from
//!   chain data alone.

#![no_std]

use soroban_sdk::{
    contract, contracterror, contractimpl, contracttype, symbol_short, token, Address, Env, Vec,
};

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    AlreadyInitialized = 1,
    NotInitialized = 2,
    NotAMember = 3,
    AlreadyContributed = 4,
    CircleFinished = 5,
    InvalidConfig = 6,
}

#[contracttype]
#[derive(Clone)]
pub enum DataKey {
    Admin,
    Token,
    Members,
    Amount,
    Round,
    /// Contributions of the current round, as a list of member addresses.
    Paid,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CircleState {
    pub admin: Address,
    pub token: Address,
    pub members: Vec<Address>,
    pub amount: i128,
    /// 0-based index of the current round; equals members.len() when done.
    pub round: u32,
    /// Who has already contributed in the current round.
    pub paid: Vec<Address>,
    /// Recipient of the current round (None once the circle is finished).
    pub next_recipient: Option<Address>,
    pub finished: bool,
}

#[contract]
pub struct ArisanContract;

#[contractimpl]
impl ArisanContract {
    /// Create the circle. `members` is also the payout order: member[0]
    /// receives round 0's pot, member[1] round 1's, and so on.
    /// `amount` is the fixed per-round contribution, in the token's
    /// smallest unit (stroops for XLM).
    pub fn initialize(
        env: Env,
        admin: Address,
        token: Address,
        members: Vec<Address>,
        amount: i128,
    ) -> Result<(), Error> {
        if env.storage().instance().has(&DataKey::Admin) {
            return Err(Error::AlreadyInitialized);
        }
        if members.len() < 2 || amount <= 0 {
            return Err(Error::InvalidConfig);
        }
        // No duplicate members: a duplicate would break the rotation
        // (one person, two turns, someone else never paid).
        for i in 0..members.len() {
            for j in (i + 1)..members.len() {
                if members.get(i).unwrap() == members.get(j).unwrap() {
                    return Err(Error::InvalidConfig);
                }
            }
        }
        admin.require_auth();

        let s = env.storage().instance();
        s.set(&DataKey::Admin, &admin);
        s.set(&DataKey::Token, &token);
        s.set(&DataKey::Members, &members);
        s.set(&DataKey::Amount, &amount);
        s.set(&DataKey::Round, &0u32);
        s.set(&DataKey::Paid, &Vec::<Address>::new(&env));

        env.events().publish(
            (symbol_short!("created"),),
            (admin, members.len(), amount),
        );
        Ok(())
    }

    /// Contribute this round's fixed amount. When the last member pays,
    /// the pot is paid out to the round's recipient in the same call.
    /// Returns true if this contribution completed the round.
    pub fn contribute(env: Env, member: Address) -> Result<bool, Error> {
        member.require_auth();
        let s = env.storage().instance();
        let members: Vec<Address> = s
            .get(&DataKey::Members)
            .ok_or(Error::NotInitialized)?;
        let round: u32 = s.get(&DataKey::Round).unwrap();
        if round >= members.len() {
            return Err(Error::CircleFinished);
        }
        if !members.contains(&member) {
            return Err(Error::NotAMember);
        }
        let mut paid: Vec<Address> = s.get(&DataKey::Paid).unwrap();
        if paid.contains(&member) {
            return Err(Error::AlreadyContributed);
        }

        let token_addr: Address = s.get(&DataKey::Token).unwrap();
        let amount: i128 = s.get(&DataKey::Amount).unwrap();
        let client = token::Client::new(&env, &token_addr);
        client.transfer(&member, &env.current_contract_address(), &amount);

        paid.push_back(member.clone());
        env.events()
            .publish((symbol_short!("contrib"), round), (member, amount));

        if paid.len() < members.len() {
            s.set(&DataKey::Paid, &paid);
            return Ok(false);
        }

        // Round complete: pay the whole pot to this round's recipient.
        let recipient = members.get(round).unwrap();
        let pot = amount * members.len() as i128;
        client.transfer(&env.current_contract_address(), &recipient, &pot);
        env.events()
            .publish((symbol_short!("payout"), round), (recipient, pot));

        s.set(&DataKey::Round, &(round + 1));
        s.set(&DataKey::Paid, &Vec::<Address>::new(&env));
        Ok(true)
    }

    /// Full public state of the circle — everything a member needs to
    /// audit who paid, who is next, and how far the rotation has gone.
    pub fn state(env: Env) -> Result<CircleState, Error> {
        let s = env.storage().instance();
        let admin: Address = s.get(&DataKey::Admin).ok_or(Error::NotInitialized)?;
        let members: Vec<Address> = s.get(&DataKey::Members).unwrap();
        let round: u32 = s.get(&DataKey::Round).unwrap();
        let finished = round >= members.len();
        Ok(CircleState {
            admin,
            token: s.get(&DataKey::Token).unwrap(),
            next_recipient: if finished {
                None
            } else {
                Some(members.get(round).unwrap())
            },
            members,
            amount: s.get(&DataKey::Amount).unwrap(),
            round,
            paid: s.get(&DataKey::Paid).unwrap(),
            finished,
        })
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use soroban_sdk::testutils::Address as _;
    use soroban_sdk::token::StellarAssetClient;

    fn setup() -> (Env, Address, Vec<Address>, Address) {
        let env = Env::default();
        env.mock_all_auths();
        let token_admin = Address::generate(&env);
        let token = env
            .register_stellar_asset_contract_v2(token_admin)
            .address();
        let members = Vec::from_array(
            &env,
            [
                Address::generate(&env),
                Address::generate(&env),
                Address::generate(&env),
            ],
        );
        let sac = StellarAssetClient::new(&env, &token);
        for m in members.iter() {
            sac.mint(&m, &1_000);
        }
        let contract = env.register(ArisanContract, ());
        (env, contract, members, token)
    }

    #[test]
    fn full_rotation_pays_everyone_once() {
        let (env, contract, members, token) = setup();
        let client = ArisanContractClient::new(&env, &contract);
        let tok = token::Client::new(&env, &token);
        client.initialize(&members.get(0).unwrap(), &token, &members, &100);

        // 3 rounds x 3 members; pot = 300 each round.
        for round in 0..3u32 {
            for (i, m) in members.iter().enumerate() {
                let done = client.contribute(&m);
                assert_eq!(done, i == 2, "round {round} member {i}");
            }
            let st = client.state();
            assert_eq!(st.round, round + 1);
            assert_eq!(st.paid.len(), 0);
        }
        assert!(client.state().finished);
        // Everyone paid 300 total and received 300 once: back to 1_000.
        for m in members.iter() {
            assert_eq!(tok.balance(&m), 1_000);
        }
        assert_eq!(tok.balance(&contract), 0);
    }

    #[test]
    fn rejects_double_contribution_and_outsiders() {
        let (env, contract, members, token) = setup();
        let client = ArisanContractClient::new(&env, &contract);
        client.initialize(&members.get(0).unwrap(), &token, &members, &100);

        client.contribute(&members.get(0).unwrap());
        assert_eq!(
            client.try_contribute(&members.get(0).unwrap()),
            Err(Ok(Error::AlreadyContributed))
        );
        let outsider = Address::generate(&env);
        assert_eq!(
            client.try_contribute(&outsider),
            Err(Ok(Error::NotAMember))
        );
    }

    #[test]
    fn rejects_bad_config() {
        let (env, contract, members, token) = setup();
        let client = ArisanContractClient::new(&env, &contract);
        let solo = Vec::from_array(&env, [members.get(0).unwrap()]);
        assert_eq!(
            client.try_initialize(&members.get(0).unwrap(), &token, &solo, &100),
            Err(Ok(Error::InvalidConfig))
        );
        let dup = Vec::from_array(
            &env,
            [members.get(0).unwrap(), members.get(0).unwrap()],
        );
        assert_eq!(
            client.try_initialize(&members.get(0).unwrap(), &token, &dup, &100),
            Err(Ok(Error::InvalidConfig))
        );
    }
}
