# Spark status

The SDK provides a standalone function to check the current operational status of the Spark network. This function does not require an SDK instance and can be called at any time, for example before initializing the SDK.

It returns the overall status of the Spark network, along with a timestamp of when the status was last updated.

The returned `ServiceStatus` has the following values:

- **Operational** - All services are fully operational.
- **Degraded** - Services are experiencing degraded performance.
- **Partial** - Services are partially unavailable.
- **Major** - Services are experiencing a major outage.
- **Unknown** - Service status is unknown.

The status comes from Spark's status service, which can be unavailable while the Spark network is running normally. An error from this call means that the status could not be checked. Show a service problem only for `ServiceStatus.degraded`, `ServiceStatus.partial` or `ServiceStatus.major`, not for an error or `ServiceStatus.unknown`.

```swift
func gettingStartedSparkStatus() async {
    do {
        let sparkStatus = try await getSparkStatus(request: GetSparkStatusRequest())

        switch sparkStatus.status {
        case .operational:
            print("Spark is fully operational")
        case .degraded:
            print("Spark is experiencing degraded performance")
        case .partial:
            print("Spark is partially unavailable")
        case .major:
            print("Spark is experiencing a major outage")
        case .unknown:
            print("Spark status is unknown")
        }

        print("Last updated: \(sparkStatus.lastUpdated)")
    } catch {
        print("Could not check the Spark status: \(error)")
    }
}
```
