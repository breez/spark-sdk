use crate::quote::ReceiveAmountBasis as SparkAmountBasis;
use crate::ssp::graphql::{
    BitcoinNetwork, ClaimStaticDepositRequestType, CurrencyUnit, ExitSpeed,
    LightningReceiveRequestStatus, LightningSendRequestStatus, SparkCoopExitRequestStatus,
    SparkFeeAttributionStatus, SparkLeavesSwapRequestStatus, SparkWalletWebhookEventType,
};
use graphql_client::GraphQLQuery;

// Define the types used as scalar types in the GraphQL schema
type PublicKey = String;
#[allow(clippy::upper_case_acronyms)]
type UUID = String;
type DateTime = chrono::DateTime<chrono::Utc>;
type Hash32 = String;
type Long = u64;

// Define fragmented types for GraphQL queries

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone",
    extern_enums("BitcoinNetwork", "ClaimStaticDepositRequestType")
)]
pub(crate) struct ClaimStaticDeposit;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone",
    extern_enums("BitcoinNetwork", "CurrencyUnit")
)]
pub(crate) struct CreateInstantStaticDepositQuote;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone"
)]
pub(crate) struct CreateClaimInstantStaticDeposit;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize",
    extern_enums(
        "CurrencyUnit",
        "ExitSpeed",
        "BitcoinNetwork",
        "SparkCoopExitRequestStatus",
    )
)]
pub(crate) struct CompleteCoopExit;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize",
    extern_enums("BitcoinNetwork", "CurrencyUnit")
)]
pub(crate) struct CoopExitFeeQuote;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize"
)]
pub(crate) struct GetChallenge;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize",
    extern_enums("CurrencyUnit")
)]
pub(crate) struct LeavesSwapFeeEstimate;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize",
    extern_enums("CurrencyUnit")
)]
pub(crate) struct LightningSendFeeEstimate;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/quote_queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize",
    extern_enums("BitcoinNetwork", "SparkAmountBasis", "SparkFeeAttributionStatus")
)]
pub(crate) struct LightningReceiveQuote;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/quote_queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize",
    extern_enums("SparkAmountBasis", "SparkFeeAttributionStatus")
)]
pub(crate) struct LightningSendQuote;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize",
    extern_enums(
        "CurrencyUnit",
        "ExitSpeed",
        "BitcoinNetwork",
        "SparkCoopExitRequestStatus",
    )
)]
pub(crate) struct RequestCoopExit;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize",
    extern_enums(
        "CurrencyUnit",
        "ExitSpeed",
        "BitcoinNetwork",
        "SparkCoopExitRequestStatus",
    )
)]
pub(crate) struct RequestCoopExitWithSilentPaymentProof;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize",
    extern_enums("CurrencyUnit", "BitcoinNetwork", "SparkLeavesSwapRequestStatus",)
)]
pub(crate) struct RequestSwap;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize",
    extern_enums(
        "CurrencyUnit",
        "ExitSpeed",
        "BitcoinNetwork",
        "LightningReceiveRequestStatus",
    )
)]
pub(crate) struct RequestLightningReceive;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize",
    extern_enums("CurrencyUnit", "BitcoinNetwork", "LightningSendRequestStatus",)
)]
pub(crate) struct RequestLightningSend;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize",
    extern_enums("BitcoinNetwork")
)]
pub(crate) struct StaticDepositQuote;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize",
    extern_enums(
        "CurrencyUnit",
        "BitcoinNetwork",
        "LightningSendRequestStatus",
        "LightningReceiveRequestStatus",
        "SparkCoopExitRequestStatus",
        "SparkLeavesSwapRequestStatus"
    )
)]
pub(crate) struct Transfers;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize",
    extern_enums(
        "CurrencyUnit",
        "ExitSpeed",
        "BitcoinNetwork",
        "LightningReceiveRequestStatus",
        "LightningSendRequestStatus",
        "SparkCoopExitRequestStatus",
        "SparkLeavesSwapRequestStatus",
    )
)]
pub(crate) struct UserRequest;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/queries.graphql",
    schema_path = "schema/spark.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize"
)]
pub(crate) struct VerifyChallenge;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/webhook_queries.graphql",
    schema_path = "schema/webhook.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize",
    extern_enums("SparkWalletWebhookEventType")
)]
pub(crate) struct RegisterWalletWebhook;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/webhook_queries.graphql",
    schema_path = "schema/webhook.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize"
)]
pub(crate) struct DeleteWalletWebhook;

#[derive(GraphQLQuery)]
#[graphql(
    query_path = "schema/webhook_queries.graphql",
    schema_path = "schema/webhook.graphql",
    variables_derives = "Clone",
    response_derives = "Debug,Clone,Serialize",
    extern_enums("SparkWalletWebhookEventType")
)]
pub(crate) struct WalletWebhooks;
