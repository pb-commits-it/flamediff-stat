// Deterministic CPU workload (generate -> tokenize -> hash -> sort -> encode) for recording real
// pprof CPU profiles. -variant slow3|slow10 makes hashTokens do 3.3% or 10% more mixing rounds.
package main

import (
	"bytes"
	"flag"
	"fmt"
	"os"
	"runtime"
	"runtime/pprof"
	"sort"
)

type rng struct{ s uint64 }

func (r *rng) next() uint64 {
	r.s ^= r.s >> 12
	r.s ^= r.s << 25
	r.s ^= r.s >> 27
	return r.s * 0x2545f4914f6cdd1d
}

//go:noinline
func generate(r *rng, n int) []byte {
	alphabet := []byte("abcdefghijklmnopqrstuvwxyz     \n")
	out := make([]byte, n)
	for i := range out {
		out[i] = alphabet[r.next()%uint64(len(alphabet))]
	}
	return out
}

//go:noinline
func tokenize(text []byte) [][]byte {
	return bytes.FieldsFunc(text, func(c rune) bool { return c == ' ' || c == '\n' })
}

//go:noinline
func mix(h uint64, rounds int) uint64 {
	for i := 0; i < rounds; i++ {
		h ^= h >> 33
		h *= 0xff51afd7ed558ccd
		h ^= h >> 29
	}
	return h
}

//go:noinline
func hashTokens(tokens [][]byte, rounds int) []uint64 {
	out := make([]uint64, len(tokens))
	for i, t := range tokens {
		h := uint64(0xcbf29ce484222325)
		for _, b := range t {
			h = (h ^ uint64(b)) * 0x100000001b3
		}
		out[i] = mix(h, rounds)
	}
	return out
}

//go:noinline
func sortValues(v []uint64) { sort.Slice(v, func(i, j int) bool { return v[i] < v[j] }) }

//go:noinline
func deltaEncode(v []uint64) []byte {
	out := make([]byte, 0, len(v)*2)
	prev := uint64(0)
	for _, x := range v {
		d := x - prev
		prev = x
		for {
			b := byte(d & 0x7f)
			d >>= 7
			if d == 0 {
				out = append(out, b)
				break
			}
			out = append(out, b|0x80)
		}
	}
	return out
}

//go:noinline
func checksum(b []byte) uint64 {
	acc := uint64(0)
	for _, c := range b {
		acc = (acc<<5 | acc>>59) ^ uint64(c)
	}
	return acc
}

//go:noinline
func round(r *rng, rounds int) uint64 {
	text := generate(r, 1<<16)
	tokens := tokenize(text)
	hashes := hashTokens(tokens, rounds)
	sortValues(hashes)
	return checksum(deltaEncode(hashes))
}

func main() {
	variant := flag.String("variant", "base", "base|slow3|slow10")
	n := flag.Int("rounds", 300, "pipeline rounds")
	out := flag.String("cpuprofile", "", "write a CPU profile here")
	hz := flag.Int("hz", 497, "CPU profile sampling rate")
	flag.Parse()
	rounds := map[string]int{"base": 30, "slow3": 31, "slow10": 33}[*variant]
	if rounds == 0 {
		fmt.Fprintln(os.Stderr, "unknown variant")
		os.Exit(2)
	}
	if *out != "" {
		f, err := os.Create(*out)
		if err != nil {
			panic(err)
		}
		runtime.SetCPUProfileRate(*hz)
		if err := pprof.StartCPUProfile(f); err != nil {
			panic(err)
		}
		defer pprof.StopCPUProfile()
	}
	r := &rng{s: 0x9e3779b97f4a7c15}
	acc := uint64(0)
	for i := 0; i < *n; i++ {
		acc ^= round(r, rounds)
	}
	fmt.Printf("%016x\n", acc)
}
