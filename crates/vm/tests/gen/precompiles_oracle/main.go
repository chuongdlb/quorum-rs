package main

import (
	"crypto/rand"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math/big"
	mrand "math/rand"
	"os"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/vm"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/crypto/bls12381"
	"github.com/ethereum/go-ethereum/crypto/bn256"
)

type entry struct {
	C   string  `json:"c"`
	In  string  `json:"in"`
	Gas uint64  `json:"gas"`
	Ran bool    `json:"ran"`
	Out *string `json:"out"`
	Err *string `json:"err"`
}

var (
	rng  = mrand.New(mrand.NewSource(20240401))
	outs []entry
)

func addr(n byte) common.Address { return common.BytesToAddress([]byte{n}) }

func rec(name string, c vm.PrecompiledContract, in []byte, run bool) {
	e := entry{C: name, In: hex.EncodeToString(in), Gas: c.RequiredGas(in), Ran: run}
	if run {
		cp := append([]byte{}, in...)
		out, err := c.Run(cp)
		if string(cp) != string(in) {
			panic("input modified " + name)
		}
		if err != nil {
			s := err.Error()
			e.Err = &s
		} else {
			s := hex.EncodeToString(out)
			e.Out = &s
		}
	}
	outs = append(outs, e)
}

func randBytes(n int) []byte {
	b := make([]byte, n)
	for i := range b {
		b[i] = byte(rng.Intn(256))
		if rng.Intn(8) == 0 {
			b[i] = 0
		}
	}
	return b
}

func word(v *big.Int) []byte {
	return common.LeftPadBytes(v.Bytes(), 32)
}

func mutate(in []byte) []byte {
	b := append([]byte{}, in...)
	if len(b) == 0 {
		return b
	}
	switch rng.Intn(6) {
	case 0:
		b[rng.Intn(len(b))] ^= byte(1 << uint(rng.Intn(8)))
	case 1:
		b[rng.Intn(len(b))] = byte(rng.Intn(256))
	case 2:
		return b[:rng.Intn(len(b))]
	case 3:
		return append(b, randBytes(rng.Intn(40))...)
	case 4:
		for i := 0; i < 3; i++ {
			b[rng.Intn(len(b))] = 0xff
		}
	case 5:
		return b[:len(b)-1]
	}
	return b
}

func main() {
	N := 400
	all := map[string]vm.PrecompiledContract{
		"ecrecover":     vm.PrecompiledContractsBerlin[addr(1)],
		"sha256":        vm.PrecompiledContractsBerlin[addr(2)],
		"ripemd160":     vm.PrecompiledContractsBerlin[addr(3)],
		"identity":      vm.PrecompiledContractsBerlin[addr(4)],
		"modexp198":     vm.PrecompiledContractsIstanbul[addr(5)],
		"modexp2565":    vm.PrecompiledContractsBerlin[addr(5)],
		"bn256AddByz":   vm.PrecompiledContractsByzantium[addr(6)],
		"bn256MulByz":   vm.PrecompiledContractsByzantium[addr(7)],
		"bn256PairByz":  vm.PrecompiledContractsByzantium[addr(8)],
		"bn256AddIst":   vm.PrecompiledContractsIstanbul[addr(6)],
		"bn256MulIst":   vm.PrecompiledContractsIstanbul[addr(7)],
		"bn256PairIst":  vm.PrecompiledContractsIstanbul[addr(8)],
		"blake2f":       vm.PrecompiledContractsIstanbul[addr(9)],
		"blsG1Add":      vm.PrecompiledContractsBLS[addr(10)],
		"blsG1Mul":      vm.PrecompiledContractsBLS[addr(11)],
		"blsG1MultiExp": vm.PrecompiledContractsBLS[addr(12)],
		"blsG2Add":      vm.PrecompiledContractsBLS[addr(13)],
		"blsG2Mul":      vm.PrecompiledContractsBLS[addr(14)],
		"blsG2MultiExp": vm.PrecompiledContractsBLS[addr(15)],
		"blsPairing":    vm.PrecompiledContractsBLS[addr(16)],
		"blsMapG1":      vm.PrecompiledContractsBLS[addr(17)],
		"blsMapG2":      vm.PrecompiledContractsBLS[addr(18)],
	}
	for k, v := range all {
		if v == nil {
			panic(k)
		}
	}

	// ---- ecrecover, sha256, ripemd160, identity: random lengths 0..300
	for _, name := range []string{"sha256", "ripemd160", "identity"} {
		for i := 0; i < N; i++ {
			l := rng.Intn(301)
			if i < 40 {
				l = i * 8
			}
			rec(name, all[name], randBytes(l), true)
		}
	}
	for i := 0; i < N; i++ {
		rec("ecrecover", all["ecrecover"], randBytes(rng.Intn(301)), true)
	}
	n, _ := new(big.Int).SetString("fffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141", 16)
	half := new(big.Int).Rsh(n, 1)
	for i := 0; i < 1200; i++ {
		key, _ := crypto.GenerateKey()
		h := crypto.Keccak256(randBytes(10))
		sig, _ := crypto.Sign(h, key)
		r := new(big.Int).SetBytes(sig[:32])
		s := new(big.Int).SetBytes(sig[32:64])
		v := sig[64] + 27
		// edge values
		switch rng.Intn(14) {
		case 0:
			v = byte([]int{0, 1, 2, 3, 26, 29, 30, 37, 38, 255, 27 + 10, 27 + 11, 27 + 2, 27 + 3}[rng.Intn(14)])
		case 1:
			r = big.NewInt(0)
		case 2:
			s = big.NewInt(0)
		case 3:
			r = new(big.Int).Set(n)
		case 4:
			s = new(big.Int).Sub(n, big.NewInt(1))
		case 5:
			s = new(big.Int).Add(half, big.NewInt(1))
		case 6:
			s = new(big.Int).Sub(n, s) // high-s twin (v flipped is also valid for ecrecover)
			v ^= 1 ^ 0
			if v < 27 {
				v += 27
			}
		case 7:
			r = new(big.Int).Add(n, big.NewInt(int64(rng.Intn(5))))
		case 8:
			r = new(big.Int).Sub(n, big.NewInt(int64(1+rng.Intn(5))))
		case 9:
			r = big.NewInt(int64(1 + rng.Intn(5)))
		case 10:
			s = big.NewInt(int64(1 + rng.Intn(5)))
		}
		in := make([]byte, 0, 128)
		in = append(in, h...)
		vw := make([]byte, 32)
		vw[31] = v
		if rng.Intn(10) == 0 {
			vw[rng.Intn(31)] = byte(1 + rng.Intn(255))
		}
		in = append(in, vw...)
		in = append(in, word(new(big.Int).Mod(r, new(big.Int).Lsh(big.NewInt(1), 256)))...)
		in = append(in, word(new(big.Int).Mod(s, new(big.Int).Lsh(big.NewInt(1), 256)))...)
		switch rng.Intn(8) {
		case 0:
			in = in[:rng.Intn(129)]
		case 1:
			in = append(in, randBytes(rng.Intn(50))...)
		}
		rec("ecrecover", all["ecrecover"], in, true)
	}

	// ---- modexp
	lens := []int{0, 1, 2, 3, 4, 8, 16, 31, 32, 33, 34, 40, 63, 64, 65, 96, 100, 128, 200, 255, 256}
	for _, name := range []string{"modexp198", "modexp2565"} {
		for i := 0; i < 900; i++ {
			bl := lens[rng.Intn(len(lens))]
			el := lens[rng.Intn(len(lens))]
			ml := lens[rng.Intn(len(lens))]
			in := append(append(word(big.NewInt(int64(bl))), word(big.NewInt(int64(el)))...), word(big.NewInt(int64(ml)))...)
			body := randBytes(bl + el + ml)
			switch rng.Intn(8) {
			case 0: // zero modulus
				for j := bl + el; j < len(body); j++ {
					body[j] = 0
				}
			case 1: // modulus = 1
				for j := bl + el; j < len(body); j++ {
					body[j] = 0
				}
				if ml > 0 {
					body[len(body)-1] = 1
				}
			case 2: // zero exponent
				for j := bl; j < bl+el; j++ {
					body[j] = 0
				}
			case 3: // truncated body
				body = body[:rng.Intn(len(body)+1)]
			case 4: // exponent with single high bit
				for j := bl; j < bl+el; j++ {
					body[j] = 0
				}
				if el > 0 {
					body[bl+rng.Intn(el)] = byte(1 << uint(rng.Intn(8)))
				}
			case 5: // even modulus
				if ml > 0 {
					body[len(body)-1] &^= 1
				}
			}
			in = append(in, body...)
			if rng.Intn(20) == 0 {
				in = in[:rng.Intn(len(in)+1)]
			}
			g := all[name].RequiredGas(in)
			rec(name, all[name], in, g < 50_000_000)
		}
		// random raw inputs
		for i := 0; i < N; i++ {
			in := randBytes(rng.Intn(301))
			rec(name, all[name], in, all[name].RequiredGas(in) < 2_000_000 && len(in) < 96)
		}
		// huge / odd length words (gas only)
		for i := 0; i < 300; i++ {
			mk := func() []byte {
				w := make([]byte, 32)
				switch rng.Intn(7) {
				case 0:
					copy(w, randBytes(32))
				case 1:
					w[31-rng.Intn(8)] = byte(rng.Intn(256))
				case 2:
					w[rng.Intn(32)] = 1
				case 3:
					for j := range w {
						w[j] = 0xff
					}
				case 4:
					w[23] = 1 // 2^64
					w[31] = byte(rng.Intn(256))
				case 5:
					w[27] = 1 // 2^32
					w[31] = byte(rng.Intn(256))
				default:
					binary.BigEndian.PutUint32(w[28:], uint32(rng.Uint32()))
				}
				return w
			}
			in := append(append(mk(), mk()...), mk()...)
			in = append(in, randBytes(rng.Intn(120))...)
			rec(name, all[name], in, false)
		}
		// uint32 boundary lengths with small data (gas only; sizes too big to run)
		for _, bl := range []uint64{0, 1, 32, 1<<32 - 1, 1 << 32, 1<<32 + 1, 1<<63 - 1, 1 << 63, 1<<64 - 1} {
			for _, el := range []uint64{0, 1, 31, 32, 33, 1<<32 - 1, 1 << 32, 1<<64 - 1} {
				ml := []uint64{0, 1, 1<<32 - 1, 1 << 32, 1<<64 - 1}[rng.Intn(5)]
				in := make([]byte, 96)
				binary.BigEndian.PutUint64(in[24:], bl)
				binary.BigEndian.PutUint64(in[56:], el)
				binary.BigEndian.PutUint64(in[88:], ml)
				in = append(in, randBytes(rng.Intn(100))...)
				rec(name, all[name], in, false)
			}
		}
	}

	// ---- bn256
	randG1 := func() []byte {
		k, _ := rand.Int(rand.Reader, order256)
		return new(bn256.G1).ScalarBaseMult(k).Marshal()
	}
	randG2 := func() []byte {
		k, _ := rand.Int(rand.Reader, order256)
		return new(bn256.G2).ScalarBaseMult(k).Marshal()
	}
	pm := func() []byte { return randBytes(32) }
	pBytes, _ := new(big.Int).SetString("30644e72e131a029b85045b6181585d97816a916871ca8d3c208c16d87cfd47", 16)
	pBytes, _ = new(big.Int).SetString("30644e72e131a029b85045b6181585d97816a916871ca8d3c208c16d87cfd47", 16)
	_ = pm
	pField, _ := new(big.Int).SetString("30644e72e131a029b85045b6181585d97816a916871ca8d3c208c16d87cfd47", 16)
	_ = pBytes
	// real field modulus
	pField, _ = new(big.Int).SetString("21888242871839275222246405745257275088696311157297823662689037894645226208583", 10)
	for _, name := range []string{"bn256AddByz", "bn256AddIst"} {
		for i := 0; i < N; i++ {
			var in []byte
			switch rng.Intn(6) {
			case 0:
				in = randBytes(rng.Intn(301))
			case 1:
				in = append(randG1(), randG1()...)
			case 2:
				in = mutate(append(randG1(), randG1()...))
			case 3:
				in = append(randG1(), make([]byte, 64)...)
			case 4:
				in = randG1()
			case 5:
				in = append(word(new(big.Int).Add(pField, big.NewInt(int64(rng.Intn(3)-1)))), randBytes(32)...)
			}
			rec(name, all[name], in, true)
		}
	}
	for _, name := range []string{"bn256MulByz", "bn256MulIst"} {
		for i := 0; i < N; i++ {
			var in []byte
			switch rng.Intn(6) {
			case 0:
				in = randBytes(rng.Intn(301))
			case 1:
				in = append(randG1(), randBytes(32)...)
			case 2:
				in = mutate(append(randG1(), randBytes(32)...))
			case 3:
				sc := []*big.Int{big.NewInt(0), big.NewInt(1), order256, new(big.Int).Add(order256, big.NewInt(1)), new(big.Int).Sub(new(big.Int).Lsh(big.NewInt(1), 256), big.NewInt(1))}[rng.Intn(5)]
				in = append(randG1(), word(sc)...)
			case 4:
				in = randG1()[:rng.Intn(65)]
			case 5:
				in = append(make([]byte, 64), randBytes(32)...)
			}
			rec(name, all[name], in, true)
		}
	}
	for _, name := range []string{"bn256PairByz", "bn256PairIst"} {
		for i := 0; i < N; i++ {
			var in []byte
			switch rng.Intn(7) {
			case 0:
				in = randBytes(rng.Intn(301))
			case 1: // k random pairs
				for j := 0; j < 1+rng.Intn(3); j++ {
					in = append(in, append(randG1(), randG2()...)...)
				}
			case 2: // balanced: e(aP,Q) * e(-aP... ) = 1
				k, _ := rand.Int(rand.Reader, order256)
				a := new(bn256.G1).ScalarBaseMult(k)
				q := new(bn256.G2).ScalarBaseMult(big.NewInt(int64(1 + rng.Intn(100))))
				in = append(a.Marshal(), q.Marshal()...)
				in = append(in, new(bn256.G1).Neg(a).Marshal()...)
				in = append(in, q.Marshal()...)
			case 3:
				in = mutate(append(randG1(), randG2()...))
			case 4: // infinity members
				in = append(make([]byte, 64), randG2()...)
				if rng.Intn(2) == 0 {
					in = append(randG1(), make([]byte, 128)...)
				}
			case 5:
				in = nil
			case 6: // off-curve G2 / subgroup
				g2 := randG2()
				g2[rng.Intn(128)] ^= 1
				in = append(randG1(), g2...)
			}
			rec(name, all[name], in, true)
		}
	}

	// ---- blake2f
	for i := 0; i < N+200; i++ {
		var in []byte
		switch rng.Intn(5) {
		case 0:
			in = randBytes(rng.Intn(301))
		default:
			in = randBytes(213)
			rounds := uint32(rng.Intn(60))
			switch rng.Intn(6) {
			case 0:
				rounds = uint32(rng.Intn(5000))
			case 1:
				rounds = uint32(10 * rng.Intn(10))
			case 2:
				rounds = 0
			}
			binary.BigEndian.PutUint32(in, rounds)
			in[212] = []byte{0, 1, 0, 1, 2, 255, 3}[rng.Intn(7)]
		}
		if len(in) == 213 && binary.BigEndian.Uint32(in) > 1000000 {
			continue
		}
		rec("blake2f", all["blake2f"], in, true)
	}
	// large rounds: gas only (Run would take long): ran=false
	for i := 0; i < 20; i++ {
		in := randBytes(213)
		binary.BigEndian.PutUint32(in, rng.Uint32())
		in[212] = byte(rng.Intn(2))
		rec("blake2f", all["blake2f"], in, false)
	}

	// ---- bls12381
	p, _ := new(big.Int).SetString("1a0111ea397fe69a4b1ba7b6434bacd764774b84f38512bf6730d2a0f6b0f6241eabfffeb153ffffb9feffffffffaaab", 16)
	g1 := bls12381.NewG1()
	g2 := bls12381.NewG2()
	randScalar := func() *big.Int {
		switch rng.Intn(5) {
		case 0:
			return big.NewInt(int64(rng.Intn(4)))
		case 1:
			return g1.Q()
		case 2:
			return new(big.Int).Sub(new(big.Int).Lsh(big.NewInt(1), 256), big.NewInt(1))
		}
		k, _ := rand.Int(rand.Reader, new(big.Int).Lsh(big.NewInt(1), 256))
		return k
	}
	pg1 := func() []byte {
		return g1.EncodePoint(g1.MulScalar(g1.New(), g1.One(), randScalar()))
	}
	pg2 := func() []byte {
		return g2.EncodePoint(g2.MulScalar(g2.New(), g2.One(), randScalar()))
	}
	// on-curve but (almost surely) not in the subgroup G1 point
	pg1ns := func() []byte {
		for {
			x, _ := rand.Int(rand.Reader, p)
			y2 := new(big.Int).Exp(x, big.NewInt(3), p)
			y2.Add(y2, big.NewInt(4)).Mod(y2, p)
			y := new(big.Int).ModSqrt(y2, p)
			if y == nil {
				continue
			}
			out := make([]byte, 128)
			copy(out[16:64], common.LeftPadBytes(x.Bytes(), 48))
			copy(out[80:128], common.LeftPadBytes(y.Bytes(), 48))
			return out
		}
	}
	fe := func() []byte {
		switch rng.Intn(6) {
		case 0:
			return make([]byte, 64)
		case 1:
			return append(make([]byte, 16), common.LeftPadBytes(p.Bytes(), 48)...)
		case 2:
			return append(make([]byte, 16), common.LeftPadBytes(new(big.Int).Sub(p, big.NewInt(1)).Bytes(), 48)...)
		case 3:
			b := make([]byte, 64)
			copy(b[rng.Intn(16):], randBytes(1))
			b[rng.Intn(16)] = byte(rng.Intn(3))
			copy(b[16:], randBytes(48))
			return b
		}
		x, _ := rand.Int(rand.Reader, p)
		return append(make([]byte, 16), common.LeftPadBytes(x.Bytes(), 48)...)
	}
	pick := func(valid func() []byte, size int) []byte {
		switch rng.Intn(8) {
		case 0:
			return randBytes(size)
		case 1:
			return mutate(valid())
		case 2:
			return make([]byte, size)
		}
		return valid()
	}
	for i := 0; i < N; i++ {
		rec("blsG1Add", all["blsG1Add"], func() []byte {
			if rng.Intn(10) == 0 {
				return randBytes(rng.Intn(301))
			}
			a := pick(pg1, 128)
			if rng.Intn(6) == 0 {
				a = pg1ns()
			}
			return append(a, pick(pg1, 128)...)
		}(), true)
		rec("blsG1Mul", all["blsG1Mul"], func() []byte {
			if rng.Intn(10) == 0 {
				return randBytes(rng.Intn(301))
			}
			a := pick(pg1, 128)
			if rng.Intn(6) == 0 {
				a = pg1ns()
			}
			return append(a, word(randScalar())...)
		}(), true)
		rec("blsG1MultiExp", all["blsG1MultiExp"], func() []byte {
			if rng.Intn(10) == 0 {
				return randBytes(rng.Intn(500))
			}
			var in []byte
			for j := 0; j < 1+rng.Intn(5); j++ {
				a := pick(pg1, 128)
				if rng.Intn(8) == 0 {
					a = pg1ns()
				}
				in = append(in, a...)
				in = append(in, word(randScalar())...)
			}
			return in
		}(), true)
		rec("blsG2Add", all["blsG2Add"], func() []byte {
			if rng.Intn(10) == 0 {
				return randBytes(rng.Intn(600))
			}
			return append(pick(pg2, 256), pick(pg2, 256)...)
		}(), true)
		rec("blsG2Mul", all["blsG2Mul"], func() []byte {
			if rng.Intn(10) == 0 {
				return randBytes(rng.Intn(400))
			}
			return append(pick(pg2, 256), word(randScalar())...)
		}(), true)
		rec("blsG2MultiExp", all["blsG2MultiExp"], func() []byte {
			if rng.Intn(10) == 0 {
				return randBytes(rng.Intn(700))
			}
			var in []byte
			for j := 0; j < 1+rng.Intn(4); j++ {
				in = append(in, pick(pg2, 256)...)
				in = append(in, word(randScalar())...)
			}
			return in
		}(), true)
		rec("blsPairing", all["blsPairing"], func() []byte {
			switch rng.Intn(8) {
			case 0:
				return randBytes(rng.Intn(800))
			case 1:
				return nil
			case 2: // balanced
				k, _ := rand.Int(rand.Reader, g1.Q())
				a := g1.MulScalar(g1.New(), g1.One(), k)
				q := g2.MulScalar(g2.New(), g2.One(), big.NewInt(int64(1+rng.Intn(50))))
				na := g1.Neg(g1.New(), a)
				in := append(g1.EncodePoint(a), g2.EncodePoint(q)...)
				in = append(in, g1.EncodePoint(na)...)
				return append(in, g2.EncodePoint(q)...)
			case 3:
				return mutate(append(pg1(), pg2()...))
			case 4:
				return append(pg1ns(), pg2()...)
			}
			var in []byte
			for j := 0; j < 1+rng.Intn(3); j++ {
				in = append(in, pg1()...)
				in = append(in, pg2()...)
			}
			return in
		}(), true)
		rec("blsMapG1", all["blsMapG1"], func() []byte {
			if rng.Intn(10) == 0 {
				return randBytes(rng.Intn(100))
			}
			return fe()
		}(), true)
		rec("blsMapG2", all["blsMapG2"], func() []byte {
			if rng.Intn(10) == 0 {
				return randBytes(rng.Intn(200))
			}
			return append(fe(), fe()...)
		}(), true)
	}
	// multiexp gas for larger k (gas only plus run a few)
	for _, k := range []int{0, 1, 2, 3, 10, 126, 127, 128, 129, 200} {
		rec("blsG1MultiExp", all["blsG1MultiExp"], make([]byte, 160*k), false)
		rec("blsG2MultiExp", all["blsG2MultiExp"], make([]byte, 288*k), false)
		rec("blsG1MultiExp", all["blsG1MultiExp"], make([]byte, 160*k+7), false)
	}
	for _, k := range []int{0, 1, 2, 5} {
		rec("blsPairing", all["blsPairing"], make([]byte, 384*k), false)
	}

	f, _ := os.Create(os.Args[1])
	enc := json.NewEncoder(f)
	if err := enc.Encode(outs); err != nil {
		panic(err)
	}
	f.Close()
	fmt.Println("entries:", len(outs))
}

var order256, _ = new(big.Int).SetString("21888242871839275222246405745257275088548364400416034343698204186575808495617", 10)
