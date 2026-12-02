package main

import (
	"encoding/binary"
	"fmt"

	"github.com/syndtr/goleveldb/leveldb"
	"github.com/syndtr/goleveldb/leveldb/errors"
	"github.com/syndtr/goleveldb/leveldb/opt"
)

// openQuorumRaftDb is a verbatim copy of raft/persistence.go.
func openQuorumRaftDb(path string) (db *leveldb.DB, err error) {
	db, err = leveldb.OpenFile(path, &opt.Options{
		OpenFilesCacheCapacity: -1,
		BlockCacheCapacity:     -1,
	})
	if _, corrupted := err.(*errors.ErrCorrupted); corrupted {
		db, err = leveldb.RecoverFile(path, nil)
	}
	return
}

func stateGet(dir string) {
	db, err := openQuorumRaftDb(dir)
	if err != nil {
		die("open: %v", err)
	}
	defer db.Close()
	dat, err := db.Get([]byte("applied"), nil)
	if err == errors.ErrNotFound {
		fmt.Println("applied=0 (not found)")
		return
	} else if err != nil {
		die("get: %v", err)
	}
	fmt.Printf("applied=%d len=%d\n", binary.LittleEndian.Uint64(dat), len(dat))
}

func statePut(dir string, v uint64) {
	db, err := openQuorumRaftDb(dir)
	if err != nil {
		die("open: %v", err)
	}
	defer db.Close()
	buf := make([]byte, 8)
	binary.LittleEndian.PutUint64(buf, v)
	if err := db.Put([]byte("applied"), buf, &opt.WriteOptions{NoWriteMerge: false, Sync: false}); err != nil {
		die("put: %v", err)
	}
}
