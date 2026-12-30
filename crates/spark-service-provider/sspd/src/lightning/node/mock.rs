use super::{
    DecodedInvoice, IncomingPayment, InvoiceDescription, LightningNode, LightningNodeError,
    LightningPaymentId, OutgoingPayment,
};

pub struct MockLightningNode;

#[async_trait::async_trait]
impl LightningNode for MockLightningNode {
    async fn decode_invoice(&self, _invoice: &str) -> Result<DecodedInvoice, LightningNodeError> {
        unimplemented!()
    }

    async fn pay_invoice(
        &self,
        _invoice: &str,
        _amount_msat: Option<u64>,
        _max_total_cltv_expiry_delta: u32,
        _max_routing_fee_msat: Option<u64>,
    ) -> Result<LightningPaymentId, LightningNodeError> {
        unimplemented!()
    }

    async fn outgoing_payment(
        &self,
        _payment_hash: &[u8; 32],
    ) -> Result<Option<OutgoingPayment>, LightningNodeError> {
        unimplemented!()
    }

    async fn create_hold_invoice(
        &self,
        payment_hash: &[u8; 32],
        _amount_msat: Option<u64>,
        _expiry_secs: u32,
        _description: &InvoiceDescription,
        _min_final_cltv_expiry_delta: u16,
    ) -> Result<String, LightningNodeError> {
        Ok(format!("lnbc-mock-{}", hex::encode(payment_hash)))
    }

    fn paid_hold_invoices(&self) -> Vec<[u8; 32]> {
        unimplemented!()
    }

    async fn incoming_payment(
        &self,
        _payment_hash: &[u8; 32],
    ) -> Result<Option<IncomingPayment>, LightningNodeError> {
        unimplemented!()
    }

    async fn current_block_height(&self) -> Result<u32, LightningNodeError> {
        unimplemented!()
    }

    async fn settle_hold_invoice(
        &self,
        _payment_hash: &[u8; 32],
        _preimage: &[u8; 32],
    ) -> Result<(), LightningNodeError> {
        unimplemented!()
    }

    async fn cancel_hold_invoice(
        &self,
        _payment_hash: &[u8; 32],
    ) -> Result<(), LightningNodeError> {
        unimplemented!()
    }
}
