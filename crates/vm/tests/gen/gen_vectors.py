#!/usr/bin/env python3
"""Generates the differential test vectors for crates/vm/tests/diff.rs.

Programs are produced deterministically (seeded PRNG), run through the Go oracle
(`evm --json ... run`, GoQuorum 24.4.1) and the full stdout trace is stored, so that the Rust
test does not need Go at test time.

Usage: gen_vectors.py <path-to-go-evm-binary> <output.jsonl.gz>
"""
import gzip, json, random, subprocess, sys, os, tempfile
from concurrent.futures import ThreadPoolExecutor

EVM = sys.argv[1]
OUT = sys.argv[2]
rnd = random.Random(0x5EED_0001)

# ---------------------------------------------------------------- assembler
OPS = {
    'STOP': 0x00, 'ADD': 0x01, 'MUL': 0x02, 'SUB': 0x03, 'DIV': 0x04, 'SDIV': 0x05, 'MOD': 0x06, 'SMOD': 0x07,
    'ADDMOD': 0x08, 'MULMOD': 0x09, 'EXP': 0x0a, 'SIGNEXTEND': 0x0b,
    'LT': 0x10, 'GT': 0x11, 'SLT': 0x12, 'SGT': 0x13, 'EQ': 0x14, 'ISZERO': 0x15, 'AND': 0x16, 'OR': 0x17,
    'XOR': 0x18, 'NOT': 0x19, 'BYTE': 0x1a, 'SHL': 0x1b, 'SHR': 0x1c, 'SAR': 0x1d,
    'SHA3': 0x20,
    'ADDRESS': 0x30, 'BALANCE': 0x31, 'ORIGIN': 0x32, 'CALLER': 0x33, 'CALLVALUE': 0x34, 'CALLDATALOAD': 0x35,
    'CALLDATASIZE': 0x36, 'CALLDATACOPY': 0x37, 'CODESIZE': 0x38, 'CODECOPY': 0x39, 'GASPRICE': 0x3a,
    'EXTCODESIZE': 0x3b, 'EXTCODECOPY': 0x3c, 'RETURNDATASIZE': 0x3d, 'RETURNDATACOPY': 0x3e, 'EXTCODEHASH': 0x3f,
    'BLOCKHASH': 0x40, 'COINBASE': 0x41, 'TIMESTAMP': 0x42, 'NUMBER': 0x43, 'DIFFICULTY': 0x44, 'GASLIMIT': 0x45,
    'CHAINID': 0x46, 'SELFBALANCE': 0x47,
    'POP': 0x50, 'MLOAD': 0x51, 'MSTORE': 0x52, 'MSTORE8': 0x53, 'SLOAD': 0x54, 'SSTORE': 0x55, 'JUMP': 0x56,
    'JUMPI': 0x57, 'PC': 0x58, 'MSIZE': 0x59, 'GAS': 0x5a, 'JUMPDEST': 0x5b,
    'CREATE': 0xf0, 'CALL': 0xf1, 'CALLCODE': 0xf2, 'RETURN': 0xf3, 'DELEGATECALL': 0xf4, 'CREATE2': 0xf5,
    'STATICCALL': 0xfa, 'REVERT': 0xfd, 'INVALID': 0xfe, 'SELFDESTRUCT': 0xff,
}
POPS = {
    'STOP': 0, 'ADD': 2, 'MUL': 2, 'SUB': 2, 'DIV': 2, 'SDIV': 2, 'MOD': 2, 'SMOD': 2, 'ADDMOD': 3, 'MULMOD': 3,
    'EXP': 2, 'SIGNEXTEND': 2, 'LT': 2, 'GT': 2, 'SLT': 2, 'SGT': 2, 'EQ': 2, 'ISZERO': 1, 'AND': 2, 'OR': 2,
    'XOR': 2, 'NOT': 1, 'BYTE': 2, 'SHL': 2, 'SHR': 2, 'SAR': 2, 'SHA3': 2, 'ADDRESS': 0, 'BALANCE': 1,
    'ORIGIN': 0, 'CALLER': 0, 'CALLVALUE': 0, 'CALLDATALOAD': 1, 'CALLDATASIZE': 0, 'CALLDATACOPY': 3,
    'CODESIZE': 0, 'CODECOPY': 3, 'GASPRICE': 0, 'EXTCODESIZE': 1, 'EXTCODECOPY': 4, 'RETURNDATASIZE': 0,
    'RETURNDATACOPY': 3, 'EXTCODEHASH': 1, 'BLOCKHASH': 1, 'COINBASE': 0, 'TIMESTAMP': 0, 'NUMBER': 0,
    'DIFFICULTY': 0, 'GASLIMIT': 0, 'CHAINID': 0, 'SELFBALANCE': 0, 'POP': 1, 'MLOAD': 1, 'MSTORE': 2,
    'MSTORE8': 2, 'SLOAD': 1, 'SSTORE': 2, 'JUMP': 1, 'JUMPI': 2, 'PC': 0, 'MSIZE': 0, 'GAS': 0, 'JUMPDEST': 0,
    'CREATE': 3, 'CALL': 7, 'CALLCODE': 7, 'RETURN': 2, 'DELEGATECALL': 6, 'CREATE2': 4, 'STATICCALL': 6,
    'REVERT': 2, 'INVALID': 0, 'SELFDESTRUCT': 1,
}
for i in range(1, 33):
    OPS['PUSH%d' % i] = 0x5f + i
for i in range(1, 17):
    OPS['DUP%d' % i] = 0x7f + i
    POPS['DUP%d' % i] = i
    OPS['SWAP%d' % i] = 0x8f + i
    POPS['SWAP%d' % i] = i + 1
for i in range(0, 5):
    OPS['LOG%d' % i] = 0xa0 + i
    POPS['LOG%d' % i] = i + 2
for i in range(1, 33):
    POPS['PUSH%d' % i] = 0

M = (1 << 256) - 1


def push(v, width=None):
    if width is None:
        width = max(1, (v.bit_length() + 7) // 8)
    return bytes([0x5f + width]) + v.to_bytes(width, 'big')


def asm(items):
    out = bytearray()
    for it in items:
        if isinstance(it, str):
            out.append(OPS[it])
        elif isinstance(it, int):
            out += push(it)
        elif isinstance(it, bytes):
            out += it
        else:
            raise ValueError(it)
    return bytes(out)


def addr(n):
    return int.from_bytes(n.to_bytes(20, 'big'), 'big')


def A(s):  # address of ascii name, as common.BytesToAddress
    return int.from_bytes(s.encode().rjust(20, b'\0'), 'big')


SENDER = A('sender')
RECEIVER = A('receiver')
CONTRACTS = {0xaa: None, 0xbb: None, 0xcc: None, 0xdd: None, 0xee: None, 0xf1: None, 0xf2: None}

INTERESTING = [0, 1, 2, 3, 4, 5, 7, 8, 16, 31, 32, 33, 63, 64, 96, 100, 127, 128, 255, 256, 257, 1000, 1024,
               0xffff, 0x10000, 0xffffffff, 1 << 32, (1 << 64) - 1, 1 << 64, (1 << 128) - 1, 1 << 128,
               1 << 255, (1 << 255) - 1, (1 << 255) + 1, M, M - 1, M - 31, M - 32, 0x7fffffffffffffff,
               0x8000000000000000, 0x1fffffffe0, 0x1fffffffe1, 0xdeadbeef]


def rv():
    r = rnd.random()
    if r < 0.6:
        return rnd.choice(INTERESTING)
    if r < 0.8:
        return rnd.getrandbits(rnd.choice([8, 16, 32, 64, 128, 256]))
    return rnd.randrange(0, 200)


def small():
    return rnd.choice([0, 1, 2, 4, 8, 16, 31, 32, 33, 64, 100])


# ---------------------------------------------------------------- genesis
FORKS = {
    'frontier': {},
    'homestead': {'homesteadBlock': 0},
    'eip150': {'homesteadBlock': 0, 'eip150Block': 0},
    'eip158': {'homesteadBlock': 0, 'eip150Block': 0, 'eip155Block': 0, 'eip158Block': 0},
    'byzantium': {'homesteadBlock': 0, 'eip150Block': 0, 'eip155Block': 0, 'eip158Block': 0, 'byzantiumBlock': 0},
    'constantinople': {'homesteadBlock': 0, 'eip150Block': 0, 'eip155Block': 0, 'eip158Block': 0, 'byzantiumBlock': 0, 'constantinopleBlock': 0},
    'petersburg': {'homesteadBlock': 0, 'eip150Block': 0, 'eip155Block': 0, 'eip158Block': 0, 'byzantiumBlock': 0, 'constantinopleBlock': 0, 'petersburgBlock': 0},
    'istanbul': {'homesteadBlock': 0, 'eip150Block': 0, 'eip155Block': 0, 'eip158Block': 0, 'byzantiumBlock': 0, 'constantinopleBlock': 0, 'petersburgBlock': 0, 'istanbulBlock': 0},
    'berlin': {'homesteadBlock': 0, 'eip150Block': 0, 'eip155Block': 0, 'eip158Block': 0, 'byzantiumBlock': 0, 'constantinopleBlock': 0, 'petersburgBlock': 0, 'istanbulBlock': 0, 'berlinBlock': 0},
}


def hx(n):
    return '0x%x' % n


def contract_code():
    """Helper contracts used as call targets."""
    return {
        # stores calldata[0] at slot 1, returns 0x20 bytes holding calldatasize
        0xaa: asm([0, 'CALLDATALOAD', 1, 'SSTORE', 'CALLDATASIZE', 0, 'MSTORE', 32, 0, 'RETURN']),
        # returns 64 bytes of 0x11.. pattern
        0xbb: asm([0x1122334455667788 << 192, 0, 'MSTORE', 0x99 << 248, 32, 'MSTORE', 64, 0, 'RETURN']),
        # reverts with 4 bytes
        0xcc: asm([0xdeadbeef << 224, 0, 'MSTORE', 4, 0, 'REVERT']),
        # selfdestruct to caller
        0xdd: asm(['CALLER', 'SELFDESTRUCT']),
        # burns all gas (loop)
        0xee: asm(['JUMPDEST', 0, 'JUMP']),
        # returns the caller / address / callvalue
        0xf1: asm(['CALLER', 0, 'MSTORE', 'ADDRESS', 32, 'MSTORE', 'CALLVALUE', 64, 'MSTORE', 96, 0, 'RETURN']),
        # writes storage then reverts
        0xf2: asm([5, 5, 'SSTORE', 0, 0, 'REVERT']),
    }


def make_genesis(fork, extra_alloc=None, number=0, ts=0, coinbase=0, diff=0, gas=None, funded=True):
    alloc = {}
    for k, code in contract_code().items():
        alloc['0x%040x' % k] = {'code': '0x' + code.hex(), 'balance': hx(1000 + k), 'storage': {'0x01': '0x2a', '0x05': '0x07'}, 'nonce': '0x1'}
    if funded:
        alloc['0x%040x' % RECEIVER] = {'balance': hx(10 ** 18), 'storage': {'0x00': '0x01', '0x01': '0x02'}}
        alloc['0x%040x' % SENDER] = {'balance': hx(10 ** 18)}
    if extra_alloc:
        for k, v in extra_alloc.items():
            alloc['0x%040x' % k] = v
    cfg = {'chainId': 1337, 'ethash': {}}
    cfg.update(FORKS[fork])
    g = {'config': cfg, 'difficulty': hx(diff), 'gasLimit': hx(gas if gas else 10 ** 10), 'timestamp': hx(ts),
         'number': hx(number), 'coinbase': '0x%040x' % coinbase, 'alloc': alloc}
    return g


# ---------------------------------------------------------------- program builders
def per_op_programs():
    """Every defined opcode with randomized operands."""
    progs = []
    for name, opc in sorted(OPS.items(), key=lambda kv: kv[1]):
        if name.startswith('PUSH'):
            n = int(name[4:])
            for _ in range(2):
                progs.append(('op_' + name, bytes([opc]) + bytes(rnd.getrandbits(8) for _ in range(n)), {}))
            progs.append(('op_' + name + '_trunc', bytes([opc]) + bytes(rnd.getrandbits(8) for _ in range(max(0, n - 1 - rnd.randrange(0, n)))), {}))
            continue
        if name in ('JUMP', 'JUMPI'):
            continue
        pops = POPS[name]
        variants = 4
        if name in ('CALL', 'CALLCODE', 'DELEGATECALL', 'STATICCALL', 'CREATE', 'CREATE2'):
            continue
        for v in range(variants):
            items = []
            args = []
            for k in range(pops):
                x = rv()
                if name in ('MLOAD', 'MSTORE', 'MSTORE8', 'SHA3', 'CALLDATACOPY', 'CODECOPY', 'EXTCODECOPY',
                            'RETURNDATACOPY', 'RETURN', 'REVERT') or name.startswith('LOG'):
                    if rnd.random() < 0.8:
                        x = rnd.choice([0, 1, 31, 32, 33, 64, 100, 200, 1000])
                args.append(x)
            if name in ('BALANCE', 'EXTCODESIZE', 'EXTCODEHASH', 'EXTCODECOPY') or name == 'SELFDESTRUCT':
                a = rnd.choice([0xaa, 0xbb, 0xdd, 0x01, 0x02, 0x09, 0x1234, RECEIVER, SENDER, 0x7a, 0xcc])
                args[-1] = a if name != 'EXTCODECOPY' else a
            if name == 'BLOCKHASH':
                args[0] = rnd.choice([0, 1, 5, 6, 7, 8, 100, 255, 256, 257, 1 << 64])
            if name == 'EXTCODECOPY':
                # stack top-first: addr, memOff, codeOff, size
                args = [rnd.choice([0xaa, 0xbb, RECEIVER, 0x1234]), rnd.choice([0, 1, 32]), rnd.choice([0, 1, 5, 100]), rnd.choice([0, 1, 32, 100])]
            if name in ('SLOAD', 'SSTORE'):
                args[0] = rnd.choice([0, 1, 2, 5, 0xffff, M])
                if name == 'SSTORE':
                    args[1] = rnd.choice([0, 1, 2, 42, M])
            if name in ('CALLDATALOAD',):
                args[0] = rnd.choice([0, 1, 31, 32, 100, 1 << 64, M])
            if name in ('CALLDATACOPY', 'CODECOPY', 'RETURNDATACOPY'):
                args = [rnd.choice([0, 1, 32, 64]), rnd.choice([0, 1, 5, 40, 1 << 64]), rnd.choice([0, 1, 32, 100])]
            if name == 'SIGNEXTEND':
                args[0] = rnd.choice([0, 1, 2, 30, 31, 32, 33, 255, M])
            if name == 'BYTE':
                args[0] = rnd.choice([0, 1, 15, 30, 31, 32, 33, M])
            if name in ('SHL', 'SHR', 'SAR'):
                args[0] = rnd.choice([0, 1, 8, 127, 128, 255, 256, 257, 1 << 64, M])
            if name == 'EXP':
                args = [rnd.choice([0, 1, 2, 3, 7, 255, 256, M, 1 << 128]), rnd.choice([0, 1, 2, 3, 8, 255, 256, 257, 1 << 64, M])]
            # push so that args[0] ends up on top: push in reverse
            for x in reversed(args):
                items.append(x)
            items.append(name)
            suffix = rnd.choice([[], [], ['MSIZE'], [32, 0, 'RETURN'], [0, 'MLOAD', 'GAS'], [0, 'SLOAD']])
            progs.append(('op_%s_%d' % (name, v), asm(items + suffix), {}))
    return progs


def call_programs():
    progs = []
    targets = [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xf1, 0xf2, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09,
               RECEIVER, 0xdeadbeef, 0x7a, 0]
    for kind in ('CALL', 'CALLCODE', 'DELEGATECALL', 'STATICCALL'):
        for t in targets:
            for var in range(2):
                gas = rnd.choice([0, 100, 700, 2300, 5000, 30000, 100000, M, 1 << 64])
                value = rnd.choice([0, 0, 1, 5, 10 ** 17, 10 ** 19]) if kind in ('CALL', 'CALLCODE') else None
                ioff, isz = rnd.choice([(0, 0), (0, 32), (0, 36), (16, 64), (0, 100)])
                ooff, osz = rnd.choice([(0, 0), (0, 32), (64, 64), (0, 10), (128, 3)])
                pre = [0xcafebabe << 224, 0, 'MSTORE', 0x0102030405060708 << 192, 32, 'MSTORE']
                # stack (top first): gas, addr, [value], inoff, insz, outoff, outsz
                st = [gas, t] + ([value] if value is not None else []) + [ioff, isz, ooff, osz]
                items = pre + list(reversed(st)) + [kind, 'RETURNDATASIZE', 'MSIZE', 0, 'MLOAD']
                if rnd.random() < 0.5:
                    items += [rnd.choice([0, 1, 32, 100]), rnd.choice([0, 1, 32]), rnd.choice([0, 32]), 'RETURNDATACOPY']
                progs.append(('%s_%x_%d' % (kind, t, var), asm(items), {}))
    # create / create2 from within a program
    for kind in ('CREATE', 'CREATE2'):
        for var in range(8):
            initcode = rnd.choice([
                asm([0x2a, 0, 'MSTORE8', 1, 0, 'RETURN']),           # returns 1 byte
                asm([0, 0, 'RETURN']),                                   # empty
                asm([0xfe, 0, 'MSTORE8', 1, 0, 'REVERT']),
                asm(['INVALID']),
                asm([0x60, 0, 'MSTORE8', 5, 5, 'SSTORE', 1, 0, 'RETURN']),
                asm([0, 'CALLDATALOAD', 'POP', 33, 0, 'RETURN']),
            ])
            n = len(initcode)
            mem = []
            # write initcode into memory with MSTORE of right-padded word(s)
            padded = initcode.ljust(((n + 31) // 32) * 32, b'\0')
            for i in range(0, len(padded), 32):
                mem += [int.from_bytes(padded[i:i + 32], 'big'), i, 'MSTORE']
            value = rnd.choice([0, 1, 100, 10 ** 19])
            salt = rnd.choice([0, 1, 0xdeadbeef])
            st = [value, 0, n] + ([salt] if kind == 'CREATE2' else [])
            items = mem + list(reversed(st)) + [kind, 'DUP1', 'EXTCODESIZE', 'SWAP1', 'BALANCE']
            progs.append(('%s_%d' % (kind, var), asm(items), {}))
    return progs


def label_programs():
    """JUMP / JUMPI with valid and invalid destinations, loops."""
    progs = []
    # valid forward jump
    progs.append(('jump_ok', asm([push(5, 1), 'JUMP', 'INVALID', 'JUMPDEST', 1, 'PC']), {}))
    progs.append(('jump_bad', asm([push(4, 1), 'JUMP', 'STOP', 'JUMPDEST']), {}))
    progs.append(('jump_into_push', asm([push(4, 1), 'JUMP', 'PUSH1', 0x5b, 'STOP']), {}))
    progs.append(('jump_far', asm([1 << 64, 'JUMP']), {}))
    progs.append(('jump_huge', asm([M, 'JUMP']), {}))
    progs.append(('jumpi_taken', asm([1, push(6, 1), 'JUMPI', 'INVALID', 'JUMPDEST', 7]), {}))
    progs.append(('jumpi_not_taken', asm([0, push(6, 1), 'JUMPI', 7, 'JUMPDEST', 8]), {}))
    progs.append(('jumpi_bad_not_taken', asm([0, 3, 'JUMPI', 9]), {}))
    progs.append(('jumpi_bad_taken', asm([1, 3, 'JUMPI', 9]), {}))
    # counted loop: for i in 0..N: sstore(i, i)
    for n in (3, 10, 30):
        # i = 0; loop: JUMPDEST; DUP1 DUP1 SSTORE; 1 ADD; DUP1 n GT? ...
        body = [0, 'JUMPDEST', 'DUP1', 'DUP1', 'SSTORE', 1, 'ADD', 'DUP1', n, 'GT']
        # layout: 0:PUSH1 0 (2) ; 2: JUMPDEST ; we jump to 2
        code = asm([push(0, 1), 'JUMPDEST', 'DUP1', 'DUP1', 'SSTORE', push(1, 1), 'ADD', 'DUP1', push(n, 1), 'GT', push(2, 1), 'JUMPI', 'STOP'])
        progs.append(('loop_sstore_%d' % n, code, {'gas': 200000}))
    # memory growing loop
    code = asm([push(0, 1), 'JUMPDEST', 'DUP1', 'DUP1', 'MSTORE', push(32, 1), 'ADD', 'DUP1', push(200, 1), 'GT', push(2, 1), 'JUMPI', 'MSIZE'])
    progs.append(('loop_mem', code, {'gas': 100000}))
    # infinite loop runs out of gas
    progs.append(('loop_oog', asm(['JUMPDEST', push(0, 1), 'JUMP']), {'gas': 3000}))
    # stack overflow via loop of PUSH
    progs.append(('stack_overflow', asm(['JUMPDEST', 1, push(0, 1), 'JUMP']), {'gas': 100000}))
    # stack underflow
    for op in ('ADD', 'POP', 'DUP1', 'SWAP1', 'MSTORE', 'SSTORE', 'CALL', 'LOG0', 'JUMPI'):
        progs.append(('underflow_' + op, asm([op]), {}))
    # dup/swap out of range
    progs.append(('dup16_under', asm([1] * 15 + ['DUP16']), {}))
    progs.append(('swap16_under', asm([1] * 16 + ['SWAP16']), {}))
    progs.append(('swap16_ok', asm([1] * 17 + ['SWAP16']), {}))
    # invalid opcodes
    for b in (0x0c, 0x0f, 0x1e, 0x21, 0x2f, 0x48, 0x49, 0x4f, 0x5c, 0xa5, 0xb0, 0xe0, 0xef, 0xf6, 0xfb, 0xfc, 0xfe):
        progs.append(('invalid_%02x' % b, asm([1, 2, bytes([b])]), {}))
    return progs


def storage_programs():
    progs = []
    seqs = [(0, 0), (0, 1), (1, 0), (1, 1), (1, 2), (2, 1), (2, 0), (0, 2), (5, 5), (5, 0), (0, 7)]
    for a, b in seqs:
        for slot in (0, 1, 5, 9):
            progs.append(('sstore_%d_%d_s%d' % (a, b, slot), asm([a, slot, 'SSTORE', b, slot, 'SSTORE', slot, 'SLOAD', 'POP', slot, 'SLOAD']), {}))
    # sload cold/warm
    progs.append(('sload_cold_warm', asm([1, 'SLOAD', 1, 'SLOAD', 2, 'SLOAD', 2, 'SLOAD']), {}))
    progs.append(('sstore_low_gas', asm([1, 1, 'SSTORE']), {'gas': 2305}))
    progs.append(('sstore_low_gas2', asm([1, 1, 'SSTORE']), {'gas': 2306}))
    progs.append(('sstore_low_gas3', asm([1, 1, 'SSTORE']), {'gas': 5000}))
    progs.append(('sstore_low_gas4', asm([1, 1, 'SSTORE']), {'gas': 22105}))
    progs.append(('sstore_low_gas5', asm([1, 7, 'SSTORE']), {'gas': 22200}))
    progs.append(('sstore_low_gas6', asm([1, 7, 'SSTORE']), {'gas': 25300}))
    # access list behaviour
    progs.append(('balance_cold_warm', asm([0xaa, 'BALANCE', 0xaa, 'BALANCE', 'ADDRESS', 'BALANCE', 'ORIGIN', 'BALANCE']), {}))
    progs.append(('extcode_cold_warm', asm([0xaa, 'EXTCODESIZE', 0xaa, 'EXTCODEHASH', 0xaa, 'EXTCODESIZE', 1, 'EXTCODESIZE', 0x9999, 'EXTCODEHASH']), {}))
    progs.append(('selfdestruct_self', asm(['ADDRESS', 'SELFDESTRUCT']), {}))
    progs.append(('selfdestruct_new', asm([0x12345, 'SELFDESTRUCT']), {}))
    progs.append(('selfdestruct_cold', asm([0xbb, 'SELFDESTRUCT']), {}))
    progs.append(('selfdestruct_oog', asm([0x12345, 'SELFDESTRUCT']), {'gas': 100}))
    # logs
    for n in range(5):
        data = [0xaabbccdd << 224, 0, 'MSTORE']
        topics = [rnd.getrandbits(256) for _ in range(n)]
        progs.append(('log%d' % n, asm(data + list(reversed(topics)) + [rnd.choice([4, 32, 0]), 0, 'LOG%d' % n]), {}))
    progs.append(('log_static', asm([0, 0, 'LOG0']), {}))
    # sha3
    progs.append(('sha3_0', asm([0, 0, 'SHA3']), {}))
    progs.append(('sha3_big', asm([0xdeadbeef, 0, 'MSTORE', 100, 0, 'SHA3']), {}))
    # memory expansions
    for off in (0, 31, 32, 1000, 0xffff, 0x1fffffffe0, 0x1fffffffe1, 1 << 32, 1 << 64, M):
        progs.append(('mstore_off_%x' % off, asm([1, off, 'MSTORE']), {'gas': 1000000}))
        progs.append(('mload_off_%x' % off, asm([off, 'MLOAD']), {'gas': 1000000}))
        progs.append(('mstore8_off_%x' % off, asm([1, off, 'MSTORE8']), {'gas': 1000000}))
        progs.append(('return_off_%x' % off, asm([32, off, 'RETURN']), {'gas': 1000000}))
        progs.append(('revert_off_%x' % off, asm([32, off, 'REVERT']), {'gas': 1000000}))
        progs.append(('codecopy_off_%x' % off, asm([32, off, 0, 'CODECOPY']), {'gas': 1000000}))
        progs.append(('calldatacopy_off_%x' % off, asm([32, 0, off, 'CALLDATACOPY']), {'gas': 1000000}))
        progs.append(('retdatacopy_off_%x' % off, asm([32, off, 0, 'RETURNDATACOPY']), {'gas': 1000000}))
    # returndata
    progs.append(('retdata_oob', asm([0, 0, 0, 0, 0, 0xbb, 5000, 'STATICCALL', 'POP', 65, 0, 0, 'RETURNDATACOPY']), {}))
    progs.append(('retdata_ok', asm([0, 0, 0, 0, 0, 0xbb, 5000, 'STATICCALL', 'POP', 64, 0, 0, 'RETURNDATACOPY', 0, 'MLOAD']), {}))
    progs.append(('retdata_overflow', asm([0, 0, 0, 0, 0, 0xbb, 5000, 'STATICCALL', 'POP', 1, M, 0, 'RETURNDATACOPY']), {}))
    # static call write protection
    progs.append(('static_write', asm([0, 0, 0, 0, 0, 0xaa, 100000, 'STATICCALL', 'RETURNDATASIZE']), {}))
    progs.append(('static_create_in_static', asm([0, 0, 0, 0, 0, 0xf2, 100000, 'STATICCALL']), {}))
    return progs


def input_programs():
    progs = []
    data = bytes(rnd.getrandbits(8) for _ in range(70))
    progs.append(('calldata_ops', asm([0, 'CALLDATALOAD', 1, 'CALLDATALOAD', 40, 'CALLDATALOAD', 70, 'CALLDATALOAD', 'CALLDATASIZE',
                                       32, 3, 0, 'CALLDATACOPY', 0, 'MLOAD', 100, 0, 5, 'CALLDATACOPY', 'MSIZE']), {'input': data.hex()}))
    progs.append(('env_ops', asm(['ADDRESS', 'ORIGIN', 'CALLER', 'CALLVALUE', 'GASPRICE', 'COINBASE', 'TIMESTAMP', 'NUMBER',
                                   'DIFFICULTY', 'GASLIMIT', 'CHAINID', 'SELFBALANCE', 'CODESIZE', 'GAS', 'PC', 'MSIZE']),
                  {'value': '1', 'price': '7', 'env': True}))
    progs.append(('env_ops_novalue', asm(['ADDRESS', 'ORIGIN', 'CALLER', 'CALLVALUE', 'GASPRICE', 'BLOCKHASH']), {'price': '3'}))
    progs.append(('value_too_much', asm(['CALLVALUE']), {'value': str(10 ** 30), 'env': True}))
    return progs


def random_programs(n):
    progs = []
    names = [k for k in OPS if not k.startswith('PUSH') and k not in ('JUMP', 'JUMPI', 'INVALID', 'SELFDESTRUCT', 'STOP')]
    # weight cheap arithmetic
    for i in range(n):
        items = []
        depth = 0
        ln = rnd.randrange(3, 40)
        for _ in range(ln):
            r = rnd.random()
            if r < 0.35 or depth < 3:
                items.append(rv())
                depth += 1
                continue
            name = rnd.choice(names)
            if name.startswith('LOG') and rnd.random() < 0.7:
                continue
            pops = POPS[name]
            if pops > depth and rnd.random() < 0.97:
                for _ in range(pops - depth):
                    items.append(rv())
                    depth += 1
            if name in ('CALL', 'CALLCODE', 'DELEGATECALL', 'STATICCALL', 'CREATE', 'CREATE2'):
                continue
            items.append(name)
            depth = max(0, depth - pops)
            # push counts
            if name in ('ADD', 'MUL', 'SUB', 'DIV', 'SDIV', 'MOD', 'SMOD', 'ADDMOD', 'MULMOD', 'EXP', 'SIGNEXTEND', 'LT', 'GT', 'SLT',
                        'SGT', 'EQ', 'ISZERO', 'AND', 'OR', 'XOR', 'NOT', 'BYTE', 'SHL', 'SHR', 'SAR', 'SHA3', 'BALANCE',
                        'CALLDATALOAD', 'EXTCODESIZE', 'EXTCODEHASH', 'BLOCKHASH', 'MLOAD', 'SLOAD', 'ADDRESS', 'ORIGIN', 'CALLER',
                        'CALLVALUE', 'CALLDATASIZE', 'CODESIZE', 'GASPRICE', 'RETURNDATASIZE', 'COINBASE', 'TIMESTAMP', 'NUMBER',
                        'DIFFICULTY', 'GASLIMIT', 'CHAINID', 'SELFBALANCE', 'PC', 'MSIZE', 'GAS'):
                depth += 1
            elif name.startswith('DUP'):
                depth += int(name[3:]) + 1
            elif name.startswith('SWAP'):
                depth += int(name[4:]) + 1
        progs.append(('random_%d' % i, asm(items), {}))
    return progs


def create_mode_programs():
    progs = []
    # (name, initcode)
    inits = {
        'ret1': asm([0x2a, 0, 'MSTORE8', 1, 0, 'RETURN']),
        'ret_empty': asm([0, 0, 'RETURN']),
        'revert': asm([0xab, 0, 'MSTORE8', 1, 0, 'REVERT']),
        'invalid': asm(['INVALID']),
        'storage': asm([5, 1, 'SSTORE', 0x60, 0, 'MSTORE8', 1, 0, 'RETURN']),
        'ret_ef': asm([0xef, 0, 'MSTORE8', 1, 0, 'RETURN']),
        'big': asm([0x6000, 0, 'MSTORE', 0x6001, 0, 'RETURN']),     # 0x6001 bytes = 24577 (> 24576)
        'ok24576': asm([0x6000, 0, 'RETURN']),
        'callvalue': asm(['CALLVALUE', 'CALLER', 'ADDRESS', 'ORIGIN', 'CODESIZE', 3, 0, 'RETURN']),
        'selfdestruct': asm([0, 'SELFDESTRUCT']),
        'oog': asm(['JUMPDEST', 0, 'JUMP']),
    }
    for nm, code in inits.items():
        progs.append(('create_' + nm, code, {'create': True}))
        progs.append(('create_' + nm + '_gas', code, {'create': True, 'gas': rnd.choice([20000, 53000, 60000, 100000]), 'value': '5'}))
    progs.append(('create_empty', b'', {'create': True}))
    progs.append(('create_input', asm([0, 'CALLDATALOAD', 'CALLDATASIZE', 0, 'RETURN']), {'create': True, 'input': 'deadbeefcafe'}))
    return progs


# ---------------------------------------------------------------- assembling vectors
def build():
    vecs = []

    def add(name, code, o, fork='berlin', genesis=True, **kw):
        v = {'name': '%s@%s' % (name, fork if genesis else 'default'),
             'code': code.hex(), 'input': o.get('input', ''), 'gas': o.get('gas', 100000),
             'value': o.get('value', '0'), 'price': o.get('price', '0'), 'create': bool(o.get('create'))}
        if genesis:
            gk = dict(number=7, ts=5, coinbase=0xcc, diff=0x20000, gas=v['gas'])
            v['genesis'] = make_genesis(fork, **gk)
        else:
            v['genesis'] = None
        vecs.append(v)

    base = []
    base += per_op_programs()
    base += call_programs()
    base += label_programs()
    base += storage_programs()
    base += input_programs()
    base += random_programs(120)
    base += create_mode_programs()

    for name, code, o in base:
        # the default environment (no prestate) for a subset, genesis (berlin) for all
        add(name, code, o)
    # every opcode program also under every fork (subset to bound size)
    forks = [f for f in FORKS if f != 'berlin']
    sample = [b for b in base if not b[0].startswith('random_')]
    rnd2 = random.Random(77)
    for f in forks:
        for name, code, o in rnd2.sample(sample, 30):
            add(name, code, o, fork=f)
        for name, code, o in rnd2.sample([b for b in base if b[0].startswith('random_')], 6):
            add(name, code, o, fork=f)
    # no-prestate runs (AllEthashProtocolChanges, zero env)
    for name, code, o in rnd2.sample(base, 50):
        add(name, code, o, genesis=False)
    return vecs


def run_oracle(v):
    with tempfile.TemporaryDirectory() as td:
        args = [EVM, '--json', '--code', v['code'], '--gas', str(v['gas']), '--value', v['value'], '--price', v['price'], '--input', v['input']]
        if v['genesis'] is not None:
            p = os.path.join(td, 'g.json')
            json.dump(v['genesis'], open(p, 'w'))
            args += ['--prestate', p]
            args += ['--sender', '0x%040x' % SENDER, '--receiver', '0x%040x' % RECEIVER]
        if v['create']:
            args.append('--create')
        args.append('run')
        r = subprocess.run(args, capture_output=True, timeout=120)
        return r.stdout.decode('utf-8'), r.returncode, r.stderr.decode('utf-8')


def main():
    vecs = build()
    print('vectors:', len(vecs), file=sys.stderr)
    with ThreadPoolExecutor(8) as ex:
        results = list(ex.map(run_oracle, vecs))
    kept = 0
    with gzip.GzipFile(OUT, 'wb', mtime=0) as f:
        for v, (out, rc, err) in zip(vecs, results):
            if rc != 0:
                print('oracle failed', v['name'], rc, err[:200], file=sys.stderr)
                continue
            if len(out) > 60000:
                print('skip too large', v['name'], len(out), file=sys.stderr)
                continue
            v['stdout'] = out
            f.write((json.dumps(v, sort_keys=True) + '\n').encode())
            kept += 1
    print('kept', kept, file=sys.stderr)


main()
