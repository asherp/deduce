use std::str::FromStr;
use std::sync::Mutex;

use async_trait::async_trait;
use deduce_protocol::cashu::nuts::{Id, Proof, SecretKey, Token};
use deduce_protocol::cashu::secret::Secret;
use deduce_protocol::cashu::{Amount, MintUrl};
use deduce_protocol::{ChatMessage, CurrencyUnit, ModelId, Role, Usage};

use super::*;
use crate::ledger::UnverifiedDevLedger;

struct FakeUpstream {
    usage: Usage,
    calls: Mutex<Vec<(String, u32)>>,
}

#[async_trait]
impl Upstream for FakeUpstream {
    async fn chat(&self, model: &str, _: &[ChatMessage], max_tokens: u32) -> Result<(String, Usage), String> {
        self.calls.lock().unwrap().push((model.into(), max_tokens));
        Ok(("42".into(), self.usage))
    }
}

fn token(unit: CurrencyUnit, amount: u64) -> String {
    let proof = Proof::new(
        Amount::from(amount),
        Id::from_str("009a1f293253e41e").unwrap(),
        Secret::generate(),
        SecretKey::generate().public_key(),
    );
    Token::new(MintUrl::from_str("http://localhost:3338").unwrap(), vec![proof], None, unit).to_string()
}

fn state(usage: Usage) -> (AppState, Arc<FakeUpstream>) {
    let config: MintConfig = toml::from_str(include_str!("../mint.example.toml")).unwrap();
    let up = Arc::new(FakeUpstream { usage, calls: Mutex::default() });
    (AppState { config, ledger: Arc::new(UnverifiedDevLedger), upstream: up.clone() }, up)
}

fn request(input_units: u64, output_units: u64, max_tokens: u32) -> RedeemRequest {
    let m = ModelId::new("qwen3-32b");
    RedeemRequest {
        input_token: token(Direction::Input.unit_for(&m), input_units),
        output_token: token(Direction::Output.unit_for(&m), output_units),
        model: m,
        messages: vec![ChatMessage { role: Role::User, content: "what is 6*7".into() }],
        max_tokens,
        change_outputs: vec![],
    }
}

#[tokio::test]
async fn proxies_and_returns_change() {
    let (s, up) = state(Usage { input_tokens: 150, output_tokens: 120 });
    let resp = redeem(&s, request(2, 4, 400)).await.unwrap();
    assert_eq!(resp.content, "42");
    assert_eq!(resp.change_amount, 2); // paid 4 units, used 2
    assert_eq!(up.calls.lock().unwrap()[0], ("qwen/qwen3-32b".to_string(), 400));
}

#[tokio::test]
async fn underpaid_output_never_reaches_upstream() {
    let (s, up) = state(Usage::default());
    let err = redeem(&s, request(2, 3, 400)).await.unwrap_err();
    assert!(matches!(err, RedeemError::Accounting(AccountingError::OutputUnderpaid { .. })));
    assert!(up.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn underpaid_input_withholds_answer() {
    let (s, _) = state(Usage { input_tokens: 250, output_tokens: 10 });
    let err = redeem(&s, request(2, 4, 400)).await.unwrap_err();
    assert!(matches!(err, RedeemError::Accounting(AccountingError::InputUnderpaid { .. })));
}

#[tokio::test]
async fn wrong_unit_is_rejected() {
    let (s, _) = state(Usage::default());
    let mut req = request(2, 4, 400);
    req.input_token = token(CurrencyUnit::Sat, 2);
    assert!(matches!(redeem(&s, req).await, Err(RedeemError::Ledger(LedgerError::WrongUnit { .. }))));
}
