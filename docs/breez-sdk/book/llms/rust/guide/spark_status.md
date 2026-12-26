# Spark status

The SDK provides a standalone function to check the current operational status of the Spark network. This function does not require an SDK instance and can be called at any time, for example before initializing the SDK.

It returns the overall status of the Spark network, along with a timestamp of when the status was last updated.

The returned `ServiceStatus` has the following values:

- **Operational** - All services are fully operational.
- **Degraded** - Services are experiencing degraded performance.
- **Partial** - Services are partially unavailable.
- **Major** - Services are experiencing a major outage.
- **Unknown** - Service status is unknown.

The status comes from Spark's status service, which can be unavailable while the Spark network is running normally. An error from this call means that the status could not be checked. Show a service problem only for `ServiceStatus::Degraded`, `ServiceStatus::Partial` or `ServiceStatus::Major`, not for an error or `ServiceStatus::Unknown`.

```rust
pub(crate) async fn getting_started_spark_status() -> Result<()> {
    let spark_status = match get_spark_status(GetSparkStatusRequest::default()).await {
        Ok(spark_status) => spark_status,
        Err(e) => {
            info!("Could not check the Spark status: {e}");
            return Ok(());
        }
    };

    match spark_status.status {
        ServiceStatus::Operational => {
            info!("Spark is fully operational");
        }
        ServiceStatus::Degraded => {
            info!("Spark is experiencing degraded performance");
        }
        ServiceStatus::Partial => {
            info!("Spark is partially unavailable");
        }
        ServiceStatus::Major => {
            info!("Spark is experiencing a major outage");
        }
        ServiceStatus::Unknown => {
            info!("Spark status is unknown");
        }
    }

    info!("Last updated: {}", spark_status.last_updated);
    Ok(())
}
```
