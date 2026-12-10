#!/bin/bash
# dbprobe.sh KIND(leveldb|freezer) HOLDER(go|rs) CONTENDER(go|rs) FLAVOR(prod|prodnb|local) SAME(1|0) PROBEDIR(bin-fix|bin-mut) ID
# holder opens the db and holds; contender must be refused; then holder is SIGKILLed (a keeper container keeps the mount, like kubelet)
# and the contender must open at once.
cd "$(cd "$(dirname "$0")" && pwd)"
kind=$1; holder=$2; cont=$3; flavor=$4; same=$5; pd=$6; id=$7
IMG=quorum-rs-evmcifs:80959f3
O=addr=172.30.0.2,username=azure,password=azurepw,file_mode=0777,dir_mode=0777,actimeo=30,mfsymlinks,nosharesock
[ "$flavor" = prodnb ] && O=$O,nobrl
if [ "$flavor" = local ]; then v1=dp1-$id; v2=$v1; docker volume create $v1 >/dev/null
else
  docker run --rm -v evmcifs-backing:/s alpine:3.20 mkdir -p /s/dp/$id
  for v in dp1-$id dp2-$id; do docker volume create --driver local --opt type=cifs --opt device=//172.30.0.2/share/dp/$id --opt o=$O $v >/dev/null; done
  v1=dp1-$id; v2=dp2-$id; [ "$same" = 1 ] && v2=$v1
fi
mk() { echo "docker run --rm --user 0 -v $PWD/oracle/oracle-linux:/oracle:ro -v $PWD/$pd/lockprobe:/lockprobe:ro"; }
cmdfor() { # who secs
  local d=/data/$kind-db
  if [ $1 = go ]; then [ $kind = leveldb ] && echo "/oracle hold $d $2" || echo "/oracle fhold $d $2"; else echo "/lockprobe $kind $d $2"; fi; }
docker run -d --name dp-keep1-$id --user 0 -v $v1:/data --entrypoint sleep $IMG 600 >/dev/null
[ "$v2" != "$v1" ] && docker run -d --name dp-keep2-$id --user 0 -v $v2:/data --entrypoint sleep $IMG 600 >/dev/null
run_detached() { docker run -d --name $1 --user 0 -v $PWD/oracle/oracle-linux:/oracle:ro -v $PWD/$pd/lockprobe:/lockprobe:ro -v $2:/data --entrypoint sh $IMG -c "$3" >/dev/null; }
run_fg() { docker run --rm --user 0 -v $PWD/oracle/oracle-linux:/oracle:ro -v $PWD/$pd/lockprobe:/lockprobe:ro -v $1:/data --entrypoint sh $IMG -c "$2" 2>&1 | tr '\n' ' ' | cut -c1-180; }
run_detached dp-holder-$id $v1 "mkdir -p /data/$kind-db; $(cmdfor $holder 60)"
for i in 1 2 3 4 5 6 7 8 9 10; do sleep 2; docker logs dp-holder-$id 2>&1 | grep -q "ready\|error" && break; done
hs=$(docker logs dp-holder-$id 2>&1 | head -2 | tr '\n' ' ' | cut -c1-150)
c1=$(run_fg $v2 "$(cmdfor $cont 1)")
docker kill dp-holder-$id >/dev/null 2>&1; sleep 0.3
c2=$(run_fg $v2 "$(cmdfor $cont 1)")
echo "$kind holder=$holder contender=$cont $flavor same=$same $pd | holder: $hs | contender while held: [$c1] | contender right after SIGKILL: [$c2]"
docker rm -f dp-holder-$id dp-keep1-$id dp-keep2-$id >/dev/null 2>&1
docker volume rm dp1-$id dp2-$id >/dev/null 2>&1
