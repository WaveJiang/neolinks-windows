# 测试素材

这两个文件由 FFmpeg 的测试图案和正弦波信号生成。它们只用于测试，常规构建直接读取成品，不需要安装 FFmpeg。

- [pattern.jpg](pattern.jpg) 是 1024 × 968 的 JPEG，用于测试图片解码、EXIF 方向、缩略图尺寸和实况封面。
- [sdr_avc.mp4](sdr_avc.mp4) 含 60 帧 640 × 360 的 H.264 视频和 880 Hz 双声道 AAC 测试音，时长 2 秒。测试既会将其附在 JPEG 之后，也会将其作为配对视频读取。

如需重新生成，请在空目录运行以下命令，确认测试通过后再替换对应文件。不同编码器版本的结果可能存在字节差异。

```powershell
ffmpeg -f lavfi -i "testsrc2=size=1024x968:rate=1" -frames:v 1 -q:v 3 -update 1 pattern.jpg
ffmpeg -f lavfi -i "testsrc2=size=640x360:rate=30" -f lavfi -i "sine=frequency=880:sample_rate=48000" -t 2 -c:v libx264 -pix_fmt yuv420p -c:a aac -b:a 128k -ac 2 sdr_avc.mp4
```
