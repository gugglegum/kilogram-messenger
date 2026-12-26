"""Audit one-way short texts with a complete 256-row receipt per window.

No payloads or session bytes are read. Runtime counters count serialized
fields. A reconstruction of the older format is a separate estimate.
"""
import argparse
import json
from pathlib import Path

from long_cycle import audit, TEXT

FIELDS = ("text", "requests", "signatures", "wire_suffixes", "wire_digests",
          "session_changes", "receipts", "encoding", "protection")


def read(directory):
    data = json.loads((directory / "records.json").read_bytes())
    summary = audit(data)
    assert summary == json.loads((directory / "summary.json").read_bytes())
    assert data["group"] == 256 and data["n"] % 256 == 0
    return data, summary


def index_cost(data):
    # If multiple cuts happen between samples their individual counters
    # are unavailable. Do not silently substitute the last cut for all.
    states = [p["states"][0] for p in data["steps"]]
    cuts = []
    for left, right in zip(states[:-1], states[1:], strict=True):
        delta = right["generation"] - left["generation"]
        assert delta in (0, 1)
        if delta:
            cuts.append(right["collection"])
    assert len(cuts) == states[-1]["generation"]
    return dict(cuts=len(cuts), metadata=sum(c["metadata_inserted"] for c in cuts),
                sorted_runs=sum(c["request_runs"] for c in cuts),
                root_merges=sum(c["root_merges"] for c in cuts) if cuts and "root_merges" in cuts[0] else None,
                all_merges=sum(c["run_merges"] for c in cuts) if cuts and "run_merges" in cuts[0] else None)


def database_cost(data, summary):
    """Split only comparable 256-message sender windows. Logical records
    inserted into the database and underlying page writes are different
    levels. Attribution by subtraction never adds the two together."""
    if data["steps"][0]["states"][0]["collection"].get("install_writes") is None:
        return None
    samples = data["steps"]
    if data["n"] < 512 or data["group"] != 256:
        return None
    assert [s["states"][0]["generation"] for s in samples] == [0] + list(range(data["n"]//256))
    cuts = [s["states"][0]["collection"] for s in samples[2:]]
    totals = {k: sum(c[k] for c in cuts) for k in cuts[0]}
    expected = 1 if data.get("ack") == "range" else 256
    assert all(c["proof_entries"] == expected for c in cuts)
    assert all(c["install_page_bytes"] % 4096 == 0 for c in cuts)
    assert all(c["proof_bytes"] <= c["proof_leaf_bytes"] <= c["tree_bytes"] for c in cuts)
    if "native_index" in totals:
        db = summary["meters"][0][0]["bytes"]
        activation = samples[1]["meters"][0][0]["bytes"] - samples[0]["meters"][0][0]["bytes"]
        for left, right, cut in zip(samples[1:-1], samples[2:], cuts, strict=True):
            actual = right["meters"][0][0]["bytes"] - left["meters"][0][0]["bytes"]
            assert actual == cut["install_writes"] == cut["native_index"] + cut["head_bytes"]
            assert cut["native_index"] >= cut["tree_bytes"] + cut["request_runs"]
            assert cut["log_bytes"] == cut["folded_bytes"] == cut["object_keys"] == 0
        assert db == activation + totals["install_writes"]
        return dict(total=db, first_dirty=activation, index=totals["native_index"],
                    checkpoints=totals["head_bytes"], proof_entries=totals["proof_entries"],
                    tree=totals["tree_bytes"], runs=totals["request_runs"],
                    directories=totals["native_index"]-totals["tree_bytes"]-totals["request_runs"])
    if "log_bytes" in totals:
        db = summary["meters"][0][0]["bytes"]
        activation = samples[1]["meters"][0][0]["bytes"] - samples[0]["meters"][0][0]["bytes"]
        for left, right, cut in zip(samples[1:-1], samples[2:], cuts, strict=True):
            actual = right["meters"][0][0]["bytes"] - left["meters"][0][0]["bytes"]
            assert actual == cut["install_writes"] == cut["log_bytes"] + cut["folded_bytes"]
            assert bool(cut["log_bytes"]) != bool(cut["folded_bytes"])
        assert db == activation + totals["install_writes"]
        return dict(total=db, first_dirty=activation, sequential=totals["log_bytes"],
                    consolidated=totals["folded_bytes"], proof_entries=totals["proof_entries"],
                    folds=[i+1 for i,c in enumerate(cuts) if c["folded_bytes"]])
    # With one proof the first cut can remain inside the checkpoint.
    # Its surviving objects move to the table on promotion at the next
    # cut. Count the move, but never charge embedded values twice.
    embedded = 0
    promoted = 0
    for i, cut in enumerate(cuts):
        if cut["inline_bytes"]:
            assert i == 0 and not cut["paged_values"] and not cut["object_keys"]
            embedded += cut["metadata_inserted"]
        else:
            extra = cut["paged_values"] - cut["metadata_inserted"]
            if extra:
                assert i == 1 and extra == embedded - cut["bytes_retired"] > 0
                promoted += extra
    db = summary["meters"][0][0]["bytes"]
    activation = samples[1]["meters"][0][0]["bytes"] - samples[0]["meters"][0][0]["bytes"]
    assert db == activation + totals["install_writes"]
    for left, right, cut in zip(samples[1:-1], samples[2:], cuts, strict=True):
        assert right["meters"][0][0]["bytes"] - left["meters"][0][0]["bytes"] == cut["install_writes"]
    fields = dict(
        first_dirty=activation, requests=totals["request_runs"],
        directories=totals["metadata_inserted"] - totals["request_runs"] - totals["tree_bytes"],
        new_proofs=totals["proof_bytes"],
        repeated_proofs=totals["proof_leaf_bytes"] - totals["proof_bytes"],
        other_tree=totals["tree_bytes"] - totals["proof_leaf_bytes"],
        object_keys=totals["object_keys"], heads=totals["head_bytes"]-embedded,
        promotion=promoted)
    assert sum(fields.values()) == activation + totals["head_bytes"] + totals["object_keys"] + totals["paged_values"]
    fields["backend_remainder"] = db - sum(fields.values())
    assert min(fields.values()) >= 0
    return dict(by_purpose=fields, total=db, page_units=totals["install_page_bytes"]//4096,
                other_writes=totals["install_writes"]-totals["install_page_bytes"],
                proof_entries=totals["proof_entries"])


def final_pack(data, summary):
    cuts = data.get("settlement")
    if cuts is None:
        return None
    sizes = []
    for side, cut in zip(data["sessions"], cuts, strict=True):
        state = cut["storage"]
        assert cut["generation"] == state["generation"] == side[1]["storage"]["generation"] + 1
        assert state["tail"] == dict(commits=0, sealed_bytes=0)
        assert not state["collection"]["outbox_written"]
        assert state["collection"]["history_appended"] == cut["meters"][1]["bytes"]
        for inc, end in zip(cut["meters"], side[1]["close_writes"], strict=True):
            assert all(value <= end[k] for k, value in inc.items())
        sizes.append(sum(m["bytes"] for m in cut["meters"]))
    total = summary["flow"]["bytes"] + sum(sizes)
    result = dict(by_peer=sizes, bytes_including_flow=total)
    if "fold" in cuts[0]:
        costs = []
        for cut in cuts:
            db, *others = cut["fold"]
            assert not any(m["bytes"] or m["syncs"] for m in others)
            costs.append(db["bytes"])
        result.update(fold=costs, with_consolidation=total+sum(costs))
    return result


def first_4096(data, summary):
    if data["n"] < 4096:
        return None
    # Compare windows with identical cut counts and no hidden receiver
    # block preparation, which can precede publication by one interval.
    step = data["steps"][16]
    assert [s["generation"] for s in step["states"]] == [15, 0]
    # Directly linked bodies are already charged in the hot interval.
    assert step["meters"][1][1]["bytes"] == step["states"][1]["journal_cost"].get("linked_bytes", 0)
    return sum(row["application"]["bytes"] for row in summary["intervals"][:16])


def measure(directory):
    data, summary = read(directory)
    n = data["n"]
    parts = []
    savings = []
    for side, meters in enumerate(summary["meters"]):
        start = data["steps"][0]["states"][side]["journal_cost"]
        end = data["steps"][-1]["states"][side]["journal_cost"]
        assert not any(start.values())
        fields = {k: end[k] for k in FIELDS}
        inline = n - end.get("linked_rows", 0)
        assert fields["text"] + end.get("linked_text", 0) == n * len(TEXT.encode())
        assert fields["requests"] == 16*inline and fields["signatures"] == 64*inline
        assert fields["wire_digests"] == 32*inline*side
        assert 0 <= end.get("linked_bytes", 0) <= meters[1]["bytes"]
        commits = n//data["group"] + (n//data["send_group"] if side == 0 else 0)
        assert fields["protection"] == 88*commits
        move = meters[2]["bytes"] - sum(fields.values())
        generations = summary["generations"][side]
        assert move >= 44*generations
        assert meters[2]["calls"] == 2*commits + generations
        fields.update(transfer=move, database=meters[0]["bytes"], archive=meters[1]["bytes"],
                      catalog=meters[3]["bytes"], queue=meters[4]["bytes"])
        assert sum(fields.values()) == sum(m["bytes"] for m in meters)
        parts.append(fields)
        savings.append({k: end[k] for k in ("prefix_saved", "session_saved", "prekey_messages")})
    assert sum(sum(p.values()) for p in parts) == summary["flow"]["bytes"]
    return dict(image=data["image"], count=n, parts=parts, saved=savings, index=index_cost(data),
                first_4096=first_4096(data, summary), final_pack=final_pack(data, summary),
                database=database_cost(data, summary))


def compare(old_directory, current):
    old, summary = read(old_directory)
    n = old["n"]
    assert n == current["count"] and old["send_group"] == 1 and n < 16384
    # Here every A cut was exactly at the start of the next receive
    # window, with no transfer of pending data. Verify from the raw log.
    steps = old["steps"]
    for left, right in zip(steps[1:-1], steps[2:], strict=True):
        delta = right["meters"][0][2]["bytes"] - left["meters"][0][2]["bytes"]
        assert delta == right["states"][0]["tail"]["sealed_bytes"] + 44*(256+1+1)
    assert steps[1]["states"][0]["generation"] == 0
    assert summary["generations"][0] == n//256 - 1
    assert current["saved"][0]["prekey_messages"] == n
    # Body lengths are inferred from the unchanged transport on the new
    # trace, checked against the first 256 envelopes from the previous EXE.
    # The prior raw file contains aggregate journal bytes, no field lengths.
    wire = current["parts"][0]["wire_suffixes"] + current["saved"][0]["prefix_saved"]
    assert wire == 265 + 126*298 + (n-127)*299
    # Batch::Change tag, empty incoming list, outgoing count, text length,
    # signature length, Olm kind and two-byte ciphertext length.
    sender = dict(text=17*n, requests=16*n, signatures=64*n, encoding=8*n,
                  wire=wire, receipts=(n//256)*3+68*n-127,
                  protection=88*(n+n//256), transfer=44*(n//256-1))
    meters = summary["meters"]
    sender["session_with_lengths"] = meters[0][2]["bytes"] - sum(sender.values())
    assert sender["session_with_lengths"] > 0
    return dict(image=old["image"], count=n, meters=meters, index=index_cost(old),
                estimated_sender_journal=sender, first_4096=first_4096(old, summary))


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O")
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("directory", type=Path)
    cli.add_argument("--previous", type=Path)
    args = cli.parse_args()
    measured = measure(args.directory)
    result = dict(current=measured)
    if args.previous:
        result["previous"] = compare(args.previous, measured)
    print(json.dumps(result, indent=2))
