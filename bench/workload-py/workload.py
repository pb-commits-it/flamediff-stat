"""Deterministic CPU workload (generate -> tokenize -> hash -> sort -> encode) for recording real
py-spy profiles. --variant slow3|slow10 makes hash_tokens do 3.3% or 10% more mixing rounds."""

import argparse

MASK = (1 << 64) - 1
ROUNDS = {"base": 30, "slow3": 31, "slow10": 33}


class Rng:
    def __init__(self, seed):
        self.s = seed

    def next(self):
        s = self.s
        s ^= s >> 12
        s ^= (s << 25) & MASK
        s ^= s >> 27
        self.s = s
        return (s * 0x2545F4914F6CDD1D) & MASK


def generate(rng, n):
    alphabet = b"abcdefghijklmnopqrstuvwxyz     \n"
    return bytes(alphabet[rng.next() % len(alphabet)] for _ in range(n))


def tokenize(text):
    return text.split()


def mix(h, rounds):
    for _ in range(rounds):
        h ^= h >> 33
        h = (h * 0xFF51AFD7ED558CCD) & MASK
        h ^= h >> 29
    return h


def hash_tokens(tokens, rounds):
    out = []
    for t in tokens:
        h = 0xCBF29CE484222325
        for b in t:
            h = ((h ^ b) * 0x100000001B3) & MASK
        out.append(mix(h, rounds))
    return out


def delta_encode(values):
    out = bytearray()
    prev = 0
    for x in values:
        d = (x - prev) & MASK
        prev = x
        while True:
            b = d & 0x7F
            d >>= 7
            if d == 0:
                out.append(b)
                break
            out.append(b | 0x80)
    return bytes(out)


def checksum(data):
    acc = 0
    for c in data:
        acc = (((acc << 5) | (acc >> 59)) & MASK) ^ c
    return acc


def one_round(rng, rounds):
    text = generate(rng, 1 << 13)
    hashes = hash_tokens(tokenize(text), rounds)
    hashes.sort()
    return checksum(delta_encode(hashes))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--variant", default="base", choices=sorted(ROUNDS))
    ap.add_argument("--rounds", type=int, default=12)
    a = ap.parse_args()
    rng = Rng(0x9E3779B97F4A7C15)
    acc = 0
    for _ in range(a.rounds):
        acc ^= one_round(rng, ROUNDS[a.variant])
    print(f"{acc:016x}")


if __name__ == "__main__":
    main()
