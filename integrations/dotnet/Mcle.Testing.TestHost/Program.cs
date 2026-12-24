// Starts an instance, prints its URL, then waits to be killed, or (with an argument) exits
// without disposing it.
using Mcle.Testing;

var environment = Environment.GetEnvironmentVariables().Keys.Cast<string>()
    .Where(k => k != "MCLE_ENDPOINT")
    .ToDictionary(k => k, k => Environment.GetEnvironmentVariable(k)!);
var instance = await McleInstance.StartAsync(new McleOptions { Environment = environment });
Console.WriteLine("url=" + instance.Client.Url);
Console.Out.Flush();
if (args.Length == 0)
{
    Thread.Sleep(TimeSpan.FromMinutes(1));
}
