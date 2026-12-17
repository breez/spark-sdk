# Spark status

The SDK provides a standalone function to check the current operational status of the Spark network. This function does not require an SDK instance and can be called at any time, for example before initializing the SDK.

It returns the overall status of the Spark network, along with a timestamp of when the status was last updated.

The returned `ServiceStatus` has the following values:

- **Operational** - All services are fully operational.
- **Degraded** - Services are experiencing degraded performance.
- **Partial** - Services are partially unavailable.
- **Major** - Services are experiencing a major outage.
- **Unknown** - Service status is unknown.

The status comes from Spark's status service, which can be unavailable while the Spark network is running normally. An error from this call means that the status could not be checked. Show a service problem only for `ServiceStatus.Degraded`, `ServiceStatus.Partial` or `ServiceStatus.Major`, not for an error or `ServiceStatus.Unknown`.

```csharp
async Task GetSparkStatus()
{
    try
    {
        var sparkStatus = await BreezSdkSparkMethods.GetSparkStatus(
            request: new GetSparkStatusRequest()
        );

        switch (sparkStatus.status)
        {
            case ServiceStatus.Operational:
                Console.WriteLine("Spark is fully operational");
                break;
            case ServiceStatus.Degraded:
                Console.WriteLine("Spark is experiencing degraded performance");
                break;
            case ServiceStatus.Partial:
                Console.WriteLine("Spark is partially unavailable");
                break;
            case ServiceStatus.Major:
                Console.WriteLine("Spark is experiencing a major outage");
                break;
            case ServiceStatus.Unknown:
                Console.WriteLine("Spark status is unknown");
                break;
        }

        Console.WriteLine($"Last updated: {sparkStatus.lastUpdated}");
    }
    catch (Exception e)
    {
        Console.WriteLine($"Could not check the Spark status: {e.Message}");
    }
}
```
