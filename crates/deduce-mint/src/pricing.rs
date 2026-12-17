//! Selling inference units for Lightning.
//!
//! [`PricedPayment`] wraps any CDK Lightning backend that works in msat and
//! presents it as a backend for one inference unit (`<model>:in` or
//! `<model>:out`). A quote for N units becomes an invoice for
//! N tokens at `msat_per_mtok`; payments received are converted back to units.
//! Inference units are not money, so melting (paying out) is refused.

use std::pin::Pin;

use async_trait::async_trait;
use cdk::StreamExt;
use cdk::Stream;
use cdk_common::payment::{
    CreateIncomingPaymentResponse, DynMintPayment, Error, Event, IncomingPaymentOptions, MakePaymentResponse,
    MintPayment, OutgoingPaymentOptions, PaymentIdentifier, PaymentQuoteResponse, SettingsResponse,
    WaitPaymentResponse,
};
use deduce_protocol::cashu::Amount;
use deduce_protocol::{CurrencyUnit, msat_for_units, units_for_msat};

pub struct PricedPayment {
    /// Backend that bills in msat.
    pub inner: DynMintPayment,
    /// The inference unit sold, e.g. `qwen3-32b:in`.
    pub unit: CurrencyUnit,
    /// Price per million tokens, in msat.
    pub msat_per_mtok: u64,
}

impl PricedPayment {
    fn to_units(&self, r: WaitPaymentResponse) -> WaitPaymentResponse {
        let msat = r.payment_amount.value();
        WaitPaymentResponse {
            payment_amount: Amount::new(units_for_msat(msat, self.msat_per_mtok), self.unit.clone()),
            ..r
        }
    }
}

#[async_trait]
impl MintPayment for PricedPayment {
    type Err = Error;

    async fn start(&self) -> Result<(), Error> {
        self.inner.start().await
    }

    async fn stop(&self) -> Result<(), Error> {
        self.inner.stop().await
    }

    async fn get_settings(&self) -> Result<SettingsResponse, Error> {
        let mut s = self.inner.get_settings().await?;
        s.unit = self.unit.to_string();
        Ok(s)
    }

    async fn create_incoming_payment_request(
        &self,
        options: IncomingPaymentOptions,
    ) -> Result<CreateIncomingPaymentResponse, Error> {
        match options {
            IncomingPaymentOptions::Bolt11(mut o) => {
                if o.amount.unit() != &self.unit {
                    return Err(Error::UnsupportedUnit);
                }
                let msat = msat_for_units(o.amount.value(), self.msat_per_mtok);
                o.amount = Amount::new(msat, CurrencyUnit::Msat);
                self.inner.create_incoming_payment_request(IncomingPaymentOptions::Bolt11(o)).await
            }
            _ => Err(Error::UnsupportedPaymentOption),
        }
    }

    async fn get_payment_quote(
        &self,
        _unit: &CurrencyUnit,
        _options: OutgoingPaymentOptions,
    ) -> Result<PaymentQuoteResponse, Error> {
        Err(Error::UnsupportedPaymentOption)
    }

    async fn make_payment(
        &self,
        _unit: &CurrencyUnit,
        _options: OutgoingPaymentOptions,
    ) -> Result<MakePaymentResponse, Error> {
        Err(Error::UnsupportedPaymentOption)
    }

    async fn wait_payment_event(&self) -> Result<Pin<Box<dyn Stream<Item = Event> + Send>>, Error> {
        let stream = self.inner.wait_payment_event().await?;
        let unit = self.unit.clone();
        let price = self.msat_per_mtok;
        Ok(Box::pin(stream.map(move |e| match e {
            Event::PaymentReceived(r) => Event::PaymentReceived(WaitPaymentResponse {
                payment_amount: Amount::new(units_for_msat(r.payment_amount.value(), price), unit.clone()),
                ..r
            }),
            other => other,
        })))
    }

    fn is_payment_event_stream_active(&self) -> bool {
        self.inner.is_payment_event_stream_active()
    }

    fn cancel_payment_event_stream(&self) {
        self.inner.cancel_payment_event_stream()
    }

    async fn check_incoming_payment_status(
        &self,
        id: &PaymentIdentifier,
    ) -> Result<Vec<WaitPaymentResponse>, Error> {
        Ok(self.inner.check_incoming_payment_status(id).await?.into_iter().map(|r| self.to_units(r)).collect())
    }

    async fn check_outgoing_payment(&self, _id: &PaymentIdentifier) -> Result<MakePaymentResponse, Error> {
        Err(Error::UnsupportedPaymentOption)
    }
}
