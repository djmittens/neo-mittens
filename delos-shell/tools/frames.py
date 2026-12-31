"""frames.py LOG: reads GTK's frame log of a twin run (GDK_DEBUG=frames) and reports each opening and closing.

For an opening: how long after the command its first frame came, and over the
motion itself (until the last instrument of the wings stands: src/board.rs's
times): frames, rate, the worst gap between two frames and how many frames
were late. Then the single frames that follow (the glass frosting, a blink, a
refresh) with how long each took to produce.
"""
import re, sys, time
MOTION_MS = 560
CLOSE_MS = 92
events, mark = [], None
for line in open(sys.argv[1], errors="replace"):
    if line.startswith("MARK"):
        words = line.split()
        mark = {"name": " ".join(words[1:3]), "at": float(words[3]) if len(words) > 3 else None, "frames": []}
        events.append(mark)
        continue
    found = re.search(r"(\d+):(\d+):([\d.]+):\s+\d+: interval=([\d.]+)\s+layout_start=([\d.]+)\s+paint_start=([\d.]+)\s+frame_end=([\d.]+)", line)
    if found and mark is not None:
        clock = int(found.group(1)) * 3600 + int(found.group(2)) * 60 + float(found.group(3))
        work = float(found.group(7))
        mark["frames"].append((clock, float(found.group(4)), work if work < 1e6 else None))  # an unset field is huge
for event in events:
    frames = event["frames"]
    if not frames:
        continue
    first = frames[0][0]
    late = ""
    if event["at"] is not None:
        day = time.localtime(event["at"])
        asked = day.tm_hour * 3600 + day.tm_min * 60 + day.tm_sec + event["at"] % 1
        late = f"first frame {1000 * (first - asked):4.0f} ms after the command; "
    span = MOTION_MS if event["name"].startswith("open") else CLOSE_MS
    moving = [frame for frame in frames[1:] if 1000 * (frame[0] - first) <= span]
    gaps = [frame[1] for frame in moving]
    work = [frame[2] for frame in moving if frame[2] is not None]
    took = 1000 * (moving[-1][0] - first) if moving else 0
    print(f"{event['name']:8s} {late}{len(moving) + 1:3d} frames in {took:3.0f} ms ({1000 * len(moving) / max(took, 1):3.0f} fps), "
          f"worst gap {max(gaps, default=0):4.1f} ms, {sum(gap > 6 for gap in gaps)} late; slowest frame {max(work, default=0):.1f} ms")
    after = [(1000 * (frame[0] - first), frame[2]) for frame in frames if 1000 * (frame[0] - first) > span and frame[2] and frame[2] > 3]
    if after:
        print("         then: " + ", ".join(f"+{at:.0f} ms a frame of {took:.1f} ms" for at, took in after[:6]))
