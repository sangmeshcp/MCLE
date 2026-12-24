using System.Text.Json;

namespace Mcle.Testing;

/// <summary>The fidelity <see cref="McleClient.AssertNoGapsAsync"/> requires.</summary>
public enum Level
{
    /// <summary>Every operation and option exists.</summary>
    L1,

    /// <summary>Data operations also behave, not only store what they are given.</summary>
    L2,
}

/// <summary>Narrows messages, invocations and requests. Unset properties are not filtered on.</summary>
public sealed record Filter
{
    public string? Cloud { get; init; }
    public string? Service { get; init; }

    /// <summary>The queue, stream or function (messages and invocations).</summary>
    public string? Name { get; init; }

    /// <summary>The operation (requests).</summary>
    public string? Op { get; init; }

    public int? Limit { get; init; }

    /// <summary>Other query parameters of the endpoint, such as <c>outcome</c>.</summary>
    public IReadOnlyDictionary<string, string> Other { get; init; } =
        new Dictionary<string, string>();

    internal string Query()
    {
        var all = new Dictionary<string, string?>
        {
            ["cloud"] = Cloud,
            ["service"] = Service,
            ["name"] = Name,
            ["op"] = Op,
            ["limit"] = Limit?.ToString(System.Globalization.CultureInfo.InvariantCulture),
        };
        foreach (var (key, value) in Other)
        {
            all[key] = value;
        }
        var query = string.Join("&", all.Where(p => p.Value is not null)
            .Select(p => $"{Uri.EscapeDataString(p.Key)}={Uri.EscapeDataString(p.Value!)}"));
        return query.Length == 0 ? "" : "?" + query;
    }
}

/// <summary>A queued or streamed message.</summary>
public sealed record Message(
    string Cloud, string Service, string Kind, string Name, string Id, string Body,
    string BodyEncoding, JsonElement Attributes, string? State);

/// <summary>A function call.</summary>
public sealed record Invocation(
    string Name, string Function, string RequestId, JsonElement Payload, JsonElement Result,
    JsonElement Error, JsonElement Logs);

/// <summary>A handled API call.</summary>
public sealed record Request(
    string Time, string RequestId, string Cloud, string Service, string Op, string Level,
    int Status, string? Outcome, string? Resource);

/// <summary>A fault rule, as in <c>--faults</c>. Unset selectors match everything.</summary>
public sealed record Fault
{
    public string? Cloud { get; init; }
    public string? Service { get; init; }
    public string? Op { get; init; }
    public string? Resource { get; init; }
    public string? Principal { get; init; }
    public FaultError? Error { get; init; }
    public int? LatencyMs { get; init; }
    public int? Times { get; init; }
}

/// <summary>The error a matching call fails with.</summary>
public sealed record FaultError(string Code, int? Status = null, string? Message = null);

/// <summary>An operation the emulator did not emulate.</summary>
public sealed record Gap(string Cloud, string Service, string Op, string Level, int Status, int Calls)
{
    public override string ToString()
    {
        var why = Level == "L0" ? "not implemented" : "stored only (L1)";
        return $"{Cloud}/{Service}/{Op}: {why}, {Calls} call(s)";
    }
}

/// <summary>The emulator could not be started or reached, or refused a management call.</summary>
public sealed class McleException : Exception
{
    public McleException(string message, Exception? inner = null)
        : base(message, inner)
    {
    }
}

/// <summary><see cref="McleClient.AssertNoGapsAsync"/> failed. Any test framework reports it.</summary>
public sealed class McleAssertionException : Exception
{
    public McleAssertionException(string message)
        : base(message)
    {
    }
}
