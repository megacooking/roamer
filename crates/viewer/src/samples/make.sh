#!/bin/bash
# Makes the pictures with which roamer-viewer tests its decoders. They show red, green, blue
# and white next to each other, and then the other way around.
#
#   dev/container/run.sh --user root --gpu --bind "$PWD/crates/viewer/src/samples:/out" \
#       host bash /out/make.sh
#
# AV1 needs a GPU of NVIDIA. The files are in Git, so this has to run only for other pictures.
set -euo pipefail
cd "$(mktemp -d)"
bands=
for color in red green blue white; do
	bands+="color=c=$color:s=480x1088:r=60:d=0.0166[$color];"
done
turned="$bands[red][green][blue][white]hstack=4,split[p][q];[q]hflip[r];[p][r]concat"
yuv="scale=out_range=pc:out_color_matrix=bt709,format=yuv420p"
# FFmpeg would convert them again if it did not know what they are.
known="setparams=range=pc:colorspace=bt709:color_primaries=bt709:color_trc=bt709"
ffmpeg -loglevel error -filter_complex "$turned,$yuv,$known" -f rawvideo plain
make() {
	local name=$1
	shift
	ffmpeg -loglevel error -f rawvideo -pix_fmt yuv420p -color_range pc -s 1920x1088 -r 60 -i plain \
		-vf "$known" -bf 0 "$@" \
		-f "${FORMAT:-$name}" video
	ffprobe -v error -show_entries packet=pos,size -of csv=p=0 video > places
	local number=1 size at
	while IFS=, read -r size at _; do
		tail -c +$((at + 1 + ${HEADER:-0})) video | head -c "$size" > "/out/$name-$number"
		number=$((number + 1))
	done < places
	rm video
}
make h264 -c:v libx264 -tune zerolatency -slices 4 -qp 18
make hevc -c:v libx265 -tune zerolatency -x265-params qp=18:repeat-headers=1:info=0:log-level=error
# Each picture in such a file has a header of 12 bytes.
FORMAT=ivf HEADER=12 make av1 -c:v av1_nvenc -tune ull -rc constqp -qp 60 -tile-columns 4
