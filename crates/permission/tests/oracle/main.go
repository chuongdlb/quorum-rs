package main

import (
	"fmt"
	"os"
	"strings"

	v1 "github.com/ethereum/go-ethereum/permission/v1/bind"
	v2 "github.com/ethereum/go-ethereum/permission/v2/bind"
)

func main() {
	switch os.Args[1] {
	case "dumpdata":
		dir := os.Args[2]
		put := func(ver, name, abi, bin string) {
			os.WriteFile(fmt.Sprintf("%s/%s/%s.abi", dir, ver, name), []byte(abi), 0644)
			os.WriteFile(fmt.Sprintf("%s/%s/%s.bin", dir, ver, name), []byte(strings.TrimPrefix(bin, "0x")), 0644)
		}
		put("v1", "PermUpgr", v1.PermUpgrABI, v1.PermUpgrBin)
		put("v1", "PermInterface", v1.PermInterfaceABI, v1.PermInterfaceBin)
		put("v1", "PermImpl", v1.PermImplABI, v1.PermImplBin)
		put("v1", "NodeManager", v1.NodeManagerABI, v1.NodeManagerBin)
		put("v1", "RoleManager", v1.RoleManagerABI, v1.RoleManagerBin)
		put("v1", "AcctManager", v1.AcctManagerABI, v1.AcctManagerBin)
		put("v1", "OrgManager", v1.OrgManagerABI, v1.OrgManagerBin)
		put("v1", "VoterManager", v1.VoterManagerABI, v1.VoterManagerBin)
		put("v2", "PermUpgr", v2.PermUpgrABI, v2.PermUpgrBin)
		put("v2", "PermInterface", v2.PermInterfaceABI, v2.PermInterfaceBin)
		put("v2", "PermImpl", v2.PermImplABI, v2.PermImplBin)
		put("v2", "NodeManager", v2.NodeManagerABI, v2.NodeManagerBin)
		put("v2", "RoleManager", v2.RoleManagerABI, v2.RoleManagerBin)
		put("v2", "AcctManager", v2.AcctManagerABI, v2.AcctManagerBin)
		put("v2", "OrgManager", v2.OrgManagerABI, v2.OrgManagerBin)
		put("v2", "VoterManager", v2.VoterManagerABI, v2.VoterManagerBin)
	}
}
