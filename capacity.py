"""First-pass IM traffic model. Run python3 capacity.py --help for inputs."""
import argparse
import math


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name, default, help_text in [
        ("connections", 1_000_000, "concurrent device sockets"),
        ("peak", 50_000, "accepted sends per second at peak"),
        ("average", 10_000, "sustained sends per second"),
        ("bytes", 1024, "bytes per stored and delivered event, excluding overhead"),
        ("deliveries", 4.0, "mean online socket deliveries per send, including other sender devices"),
        ("inbox", 6.0, "mean user inbox updates per send, including sender, excluding channels"),
        ("sockets", 50_000, "tested socket budget per gateway at target latency"),
        ("memory", 32, "KiB of total memory per socket"),
        ("heartbeat", 30, "seconds between heartbeats"),
        ("recovery", 60, "seconds to reconnect one zone"),
    ]:
        parser.add_argument("--" + name, default=default, type=type(default), help=help_text)
    args = parser.parse_args()
    for key, value in vars(args).items():
        if not math.isfinite(value) or value < 0 or (not value and key not in ("deliveries", "inbox")):
            parser.error(f"invalid --{key}")
    if args.average > args.peak:
        parser.error("--average must be <= --peak")
    per_zone = math.ceil(args.connections / (2 * args.sockets))
    print(f"Gateways (socket floor only): {3 * per_zone} ({per_zone} per zone)")
    print(f"Fleet socket memory: {args.connections * args.memory / 2**20:,.1f} GiB")
    print(f"Heartbeat exchanges/s: {args.connections / args.heartbeat:,.0f}")
    print(f"Reconnects/s during recovery (mean): {args.connections / 3 / args.recovery:,.0f}")
    print(f"Peak inbox updates/s: {args.peak * args.inbox:,.0f}")
    print(f"Peak socket deliveries/s: {args.peak * args.deliveries:,.0f}")
    print(f"Peak delivery payload: {args.peak * args.deliveries * args.bytes * 8 / 1e9:,.3f} Gbit/s")
    daily = args.average * args.bytes * 86400 / 1e12
    print(f"Daily event payload: {daily:,.3f} TB logical, {3 * daily:,.3f} TB with three copies")


if __name__ == "__main__":
    main()
