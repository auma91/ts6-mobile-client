"""Recalculate the shared pool on each delivery event. No model or network calls."""
import argparse
import json


def seats(*, writers, reviewers, ready, reviews_due, clean_batches, failures, verified):
    values = (writers, reviewers, ready, reviews_due, clean_batches, failures)
    if any(type(n) is not int or n < 0 for n in values):
        raise ValueError("Use nonnegative counts")
    if verified is not True or failures:
        # A timeout pauses new work. A later trusted probe must explicitly clear it.
        delay = min(600, 30 * 2 ** min(5, max(0, failures - 1)))
        return dict(limit=0, add_writers=0, add_reviewers=0, probe_after_seconds=delay)
    limit = 4 if clean_batches < 2 else 6 if clean_batches < 4 else 8
    free = max(0, limit - writers - reviewers)
    add_reviews = min(reviews_due, free)
    return dict(limit=limit, add_reviewers=add_reviews,
                add_writers=min(ready, max(0, 6 - writers), free - add_reviews))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for count in ("writers", "reviewers", "ready", "reviews_due", "clean_batches", "failures"):
        parser.add_argument("--" + count.replace("_", "-"), type=int, required=True)
    parser.add_argument("--verified", action="store_true")
    print(json.dumps(seats(**vars(parser.parse_args()))))
