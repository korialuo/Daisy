/*
 * S1-6：FreeRDP 库模式最小客户端 —— 连接真实 Windows 主机并抓取首帧
 *
 * 目的：
 *   1. 验证无窗口（库模式）下能拿到远端画面
 *   2. 验证 gdi 主缓冲区的像素格式与尺寸信息可用
 *   3. 输出一张 PNG，肉眼确认画面正确
 *
 * ## 为什么不用 freerdp_client_context_new
 *
 * 官方 client/Sample 用的是高层次 API（freerdp_client_context_new），但要求自定义
 * context 继承 rdpClientContext。而 rdpClientContext 的完整定义在**未安装的私有头**
 * client/common/client_context.h 里，公开头文件只有前向声明。树外客户端无法 sizeof 它，
 * 强行传 sizeof(rdpContext) 会被库判定为 APPLICATION BUG：
 *
 *   sizeof(rdpClientContext)[3048] > instance->ContextSize[1064]
 *
 * ## 因此改用底层 API
 *
 *   freerdp_new() -> 覆盖 ContextSize -> freerdp_context_new()
 *
 * rdpContext 是完整公开的结构体，可安全继承。这条路径不依赖 client common。
 *
 * ## 关于代理
 *
 * FreeRDP 会读环境变量 / 系统代理配置。本机开着代理时，RDP 流量会被导向本地代理端口，
 * 表现为 ERRCONNECT_SECURITY_NEGO_CONNECT_FAILED。这里显式设 PROXY_TYPE_NONE 关掉。
 *
 * 凭据一律从命令行/环境变量取，绝不写进源码。
 *
 * 用法：
 *   DAISY_RDP_PASSWORD=xxx ./rdp_capture <host> [port] [user] [width] [height] [out.png]
 */

#include <freerdp/config.h>

#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#include <freerdp/constants.h>
#include <freerdp/freerdp.h>
#include <freerdp/gdi/gdi.h>
#include <freerdp/settings_types.h>
#include <winpr/synch.h>
#include <winpr/wtypes.h>

#include <zlib.h>

#define DEFAULT_SETTLE_MS 5000
#define DEFAULT_PORT 3389
#define DEFAULT_USER "Administrator"
#define DEFAULT_WIDTH 1024
#define DEFAULT_HEIGHT 768

typedef struct
{
	rdpContext context;

	BOOL have_frame;
	BOOL resize_seen;
	BYTE* frame; /* 4 字节/像素，XRGB32 的内存序为 X,R,G,B */
	size_t frame_size;
	UINT32 frame_width;
	UINT32 frame_height;
	UINT32 frame_stride;
	UINT32 dst_format;
	UINT32 frame_count;
} captureContext;

static UINT32 now_ms(void)
{
	struct timespec ts;

	if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0)
		return 0;
	return (UINT32)((UINT64)ts.tv_sec * 1000ull + (UINT64)(ts.tv_nsec / 1000000));
}

/* ---------- RDP 回调 ---------- */

static BOOL cap_begin_paint(rdpContext* context)
{
	rdpGdi* gdi = context ? context->gdi : NULL;

	if (!gdi || !gdi->primary || !gdi->primary->hdc || !gdi->primary->hdc->hwnd)
		return TRUE;
	if (gdi->primary->hdc->hwnd->invalid)
		gdi->primary->hdc->hwnd->invalid->null = TRUE;
	return TRUE;
}

/* 每帧合成完成就整屏拷贝一份。
 *
 * 注意：**首帧通常是全黑的**——此时远端桌面还没画完，立刻导出只会得到一张黑图。
 * 因此这里不做「拿到第一帧就收工」，而是持续覆盖缓冲，由 main 按 settle 时长决定何时收图。
 */
static BOOL cap_end_paint(rdpContext* context)
{
	captureContext* cap = (captureContext*)context;
	rdpGdi* gdi = NULL;
	size_t needed = 0;

	if (!context)
		return TRUE;

	gdi = context->gdi;
	if (!gdi || !gdi->primary || !gdi->primary->hdc || !gdi->primary->hdc->hwnd)
		return TRUE;
	if (!gdi->primary_buffer || gdi->width <= 0 || gdi->height <= 0)
		return TRUE;

	cap->frame_count++;

	needed = (size_t)gdi->stride * (size_t)gdi->height;
	if (cap->frame_size < needed)
	{
		BYTE* grown = (BYTE*)realloc(cap->frame, needed);

		if (!grown)
		{
			fprintf(stderr, "FATAL: 扩展帧缓冲失败 (%zu 字节)\n", needed);
			return FALSE;
		}
		cap->frame = grown;
		cap->frame_size = needed;
	}

	memcpy(cap->frame, gdi->primary_buffer, needed);
	cap->frame_width = (UINT32)gdi->width;
	cap->frame_height = (UINT32)gdi->height;
	cap->frame_stride = gdi->stride;
	cap->dst_format = gdi->dstFormat;
	cap->have_frame = TRUE;
	return TRUE;
}

static BOOL cap_desktop_resize(rdpContext* context)
{
	rdpSettings* settings = NULL;
	rdpGdi* gdi = NULL;

	if (!context)
		return FALSE;

	settings = context->settings;
	gdi = context->gdi;
	if (!settings || !gdi)
		return FALSE;

	((captureContext*)context)->resize_seen = TRUE;
	return gdi_resize(gdi, freerdp_settings_get_uint32(settings, FreeRDP_DesktopWidth),
	                  freerdp_settings_get_uint32(settings, FreeRDP_DesktopHeight));
}

static BOOL cap_pre_connect(freerdp* instance)
{
	if (!instance || !instance->context)
		return FALSE;

	/* 测试机多为自签名证书，跳过校验。仅限预研用途。 */
	return freerdp_settings_set_bool(instance->context->settings, FreeRDP_IgnoreCertificate, TRUE);
}

static BOOL cap_post_connect(freerdp* instance)
{
	rdpContext* context = NULL;

	if (!instance)
		return FALSE;

	if (!gdi_init(instance, PIXEL_FORMAT_XRGB32))
	{
		fprintf(stderr, "FATAL: gdi_init 失败\n");
		return FALSE;
	}

	context = instance->context;
	if (!context || !context->update)
	{
		fprintf(stderr, "FATAL: context->update 为空，无法挂绘制回调\n");
		return FALSE;
	}

	context->update->BeginPaint = cap_begin_paint;
	context->update->EndPaint = cap_end_paint;
	context->update->DesktopResize = cap_desktop_resize;
	return TRUE;
}

static void cap_post_disconnect(freerdp* instance)
{
	if (instance)
		gdi_free(instance);
}

static BOOL cap_context_new(freerdp* instance, rdpContext* context)
{
	if (!instance || !context)
		return FALSE;

	instance->PreConnect = cap_pre_connect;
	instance->PostConnect = cap_post_connect;
	instance->PostDisconnect = cap_post_disconnect;
	return TRUE;
}

/* ---------- PNG 输出（基于已链接的 zlib，不引入额外依赖） ---------- */

static void put_be32(BYTE* p, UINT32 v)
{
	p[0] = (BYTE)(v >> 24);
	p[1] = (BYTE)(v >> 16);
	p[2] = (BYTE)(v >> 8);
	p[3] = (BYTE)v;
}

static BOOL png_chunk(FILE* fp, const char* type, const BYTE* data, UINT32 len)
{
	BYTE head[8];
	BYTE tail[4];
	uLong crc = 0;

	put_be32(head, len);
	memcpy(head + 4, type, 4);
	if (fwrite(head, 1, sizeof(head), fp) != sizeof(head))
		return FALSE;
	if (len > 0 && fwrite(data, 1, len, fp) != len)
		return FALSE;

	crc = crc32(0L, Z_NULL, 0);
	crc = crc32(crc, (const Bytef*)type, 4);
	if (len > 0)
		crc = crc32(crc, data, len);

	put_be32(tail, (UINT32)crc);
	return fwrite(tail, 1, sizeof(tail), fp) == sizeof(tail);
}

static BOOL write_png(const char* path, const BYTE* pixels, UINT32 w, UINT32 h, UINT32 stride)
{
	static const BYTE SIGNATURE[8] = { 0x89, 'P', 'N', 'G', 0x0D, 0x0A, 0x1A, 0x0A };
	BOOL ok = FALSE;
	FILE* fp = NULL;
	BYTE* raw = NULL;
	BYTE* packed = NULL;
	uLongf packed_len = 0;
	uLong raw_len = 0;
	UINT32 y = 0;
	BYTE ihdr[13];

	raw_len = ((uLong)w * 3u + 1u) * (uLong)h;
	raw = (BYTE*)malloc(raw_len);
	if (!raw)
		goto out;

	for (y = 0; y < h; y++)
	{
		const BYTE* src = pixels + (size_t)y * stride;
		BYTE* dst = raw + (size_t)y * ((size_t)w * 3u + 1u);
		UINT32 x = 0;

		*dst++ = 0; /* filter type: None */
		for (x = 0; x < w; x++)
		{
			/*
			 * FreeRDP 的像素格式名按【内存字节序】命名，不是按逻辑通道顺序。
			 * 例：BGRA32 在内存里是 B,G,R,A；XRGB32 在内存里是 X,R,G,B。
			 * 按 B,G,R,X 读会得到偏黄画面（蓝通道取到 X=0）。
			 */
			dst[0] = src[1]; /* R */
			dst[1] = src[2]; /* G */
			dst[2] = src[3]; /* B */
			dst += 3;
			src += 4;
		}
	}

	packed_len = compressBound(raw_len);
	packed = (BYTE*)malloc(packed_len);
	if (!packed)
		goto out;
	if (compress2(packed, &packed_len, raw, raw_len, 6) != Z_OK)
		goto out;

	fp = fopen(path, "wb");
	if (!fp)
		goto out;

	put_be32(ihdr, w);
	put_be32(ihdr + 4, h);
	ihdr[8] = 8;  /* bit depth */
	ihdr[9] = 2;  /* color type: truecolor RGB */
	ihdr[10] = 0; /* compression */
	ihdr[11] = 0; /* filter */
	ihdr[12] = 0; /* interlace */

	if (fwrite(SIGNATURE, 1, sizeof(SIGNATURE), fp) != sizeof(SIGNATURE))
		goto out;
	if (!png_chunk(fp, "IHDR", ihdr, sizeof(ihdr)))
		goto out;
	if (!png_chunk(fp, "IDAT", packed, (UINT32)packed_len))
		goto out;
	if (!png_chunk(fp, "IEND", NULL, 0))
		goto out;

	ok = TRUE;

out:
	if (fp)
		fclose(fp);
	free(raw);
	free(packed);
	return ok;
}

/* ---------- main ---------- */

int main(int argc, char* argv[])
{
	int rc = 1;
	BOOL connected = FALSE;
	const char* host = NULL;
	const char* user = NULL;
	const char* password = NULL;
	const char* out_path = NULL;
	UINT32 port = DEFAULT_PORT;
	UINT32 width = DEFAULT_WIDTH;
	UINT32 height = DEFAULT_HEIGHT;
	UINT32 settle_ms = DEFAULT_SETTLE_MS;
	UINT32 deadline = 0;
	const char* settle_env = NULL;
	freerdp* instance = NULL;
	rdpContext* context = NULL;
	rdpSettings* settings = NULL;
	captureContext* cap = NULL;
	HANDLE handles[MAXIMUM_WAIT_OBJECTS];
	DWORD n_count = 0;

	if (argc < 2)
	{
		fprintf(stderr,
		        "用法: %s <host> [port] [user] [width] [height] [out.png]\n"
		        "密码通过环境变量 DAISY_RDP_PASSWORD 传入\n",
		        argv[0]);
		return 2;
	}

	host = argv[1];
	if (argc > 2)
		port = (UINT32)strtoul(argv[2], NULL, 10);
	if (argc > 3)
		user = argv[3];
	if (argc > 4)
		width = (UINT32)strtoul(argv[4], NULL, 10);
	if (argc > 5)
		height = (UINT32)strtoul(argv[5], NULL, 10);
	if (argc > 6)
		out_path = argv[6];

	if (!user)
		user = DEFAULT_USER;
	if (!out_path)
		out_path = "first_frame.png";

	password = getenv("DAISY_RDP_PASSWORD");
	if (!password)
	{
		fprintf(stderr, "缺少环境变量 DAISY_RDP_PASSWORD\n");
		return 2;
	}

	settle_env = getenv("DAISY_RDP_SETTLE_MS");
	if (settle_env && *settle_env)
		settle_ms = (UINT32)strtoul(settle_env, NULL, 10);

	printf("目标 %s:%u  用户 %s  分辨率 %ux%u  稳定期 %u ms\n", host, port, user, width, height,
	       settle_ms);

	instance = freerdp_new();
	if (!instance)
	{
		fprintf(stderr, "FATAL: freerdp_new 失败\n");
		return 1;
	}

	/* 关键顺序：必须在 freerdp_context_new 之前放大 ContextSize */
	instance->ContextSize = sizeof(captureContext);
	instance->ContextNew = cap_context_new;

	if (!freerdp_context_new(instance))
	{
		fprintf(stderr, "FATAL: freerdp_context_new 失败\n");
		goto cleanup;
	}

	context = instance->context;
	settings = context->settings;
	if (!settings)
	{
		fprintf(stderr, "FATAL: settings 为空\n");
		goto cleanup;
	}
	cap = (captureContext*)context;

	if (!freerdp_settings_set_string(settings, FreeRDP_ServerHostname, host) ||
	    !freerdp_settings_set_uint32(settings, FreeRDP_ServerPort, port) ||
	    !freerdp_settings_set_string(settings, FreeRDP_Username, user) ||
	    !freerdp_settings_set_string(settings, FreeRDP_Password, password) ||
	    !freerdp_settings_set_string(settings, FreeRDP_Domain, "") ||
	    !freerdp_settings_set_uint32(settings, FreeRDP_DesktopWidth, width) ||
	    !freerdp_settings_set_uint32(settings, FreeRDP_DesktopHeight, height) ||
	    !freerdp_settings_set_uint32(settings, FreeRDP_ColorDepth, 32) ||
	    /* 关掉代理：否则会被本机代理劫持，报 SECURITY_NEGO_CONNECT_FAILED */
	    !freerdp_settings_set_uint32(settings, FreeRDP_ProxyType, PROXY_TYPE_NONE) ||
	    !freerdp_settings_set_bool(settings, FreeRDP_SoftwareGdi, TRUE) ||
	    !freerdp_settings_set_bool(settings, FreeRDP_Authentication, TRUE) ||
	    !freerdp_settings_set_bool(settings, FreeRDP_NlaSecurity, TRUE) ||
	    !freerdp_settings_set_bool(settings, FreeRDP_TlsSecurity, TRUE) ||
	    !freerdp_settings_set_bool(settings, FreeRDP_RdpSecurity, TRUE))
	{
		fprintf(stderr, "FATAL: 写入连接参数失败\n");
		goto cleanup;
	}

	printf("正在连接 ...\n");
	if (!freerdp_connect(instance))
	{
		const UINT32 err = freerdp_get_last_error(context);
		fprintf(stderr, "连接失败：%s (0x%08X)\n", freerdp_get_last_error_string(err), err);
		goto cleanup;
	}
	connected = TRUE;
	printf("连接成功，等待画面稳定 ...\n");

	deadline = now_ms() + settle_ms;
	while (!freerdp_shall_disconnect_context(context) && now_ms() < deadline)
	{
		UINT32 remain = 0;
		DWORD wait_ms = 0;

		n_count = freerdp_get_event_handles(context, handles, MAXIMUM_WAIT_OBJECTS);
		if (n_count == 0)
		{
			fprintf(stderr, "freerdp_get_event_handles 失败\n");
			break;
		}

		remain = deadline - now_ms();
		if ((INT32)remain <= 0)
			break;
		wait_ms = remain > 200u ? 200u : remain;

		if (WaitForMultipleObjects(n_count, handles, FALSE, wait_ms) == WAIT_FAILED)
		{
			fprintf(stderr, "WaitForMultipleObjects 失败\n");
			break;
		}

		if (!freerdp_check_event_handles(context))
		{
			const UINT32 err = freerdp_get_last_error(context);
			fprintf(stderr, "事件处理失败：%s (0x%08X)\n", freerdp_get_last_error_string(err), err);
			break;
		}
	}

	if (cap->have_frame)
	{
		if (write_png(out_path, cap->frame, cap->frame_width, cap->frame_height,
		              cap->frame_stride))
		{
			printf("已写出 %s（共处理 %u 个绘制帧，resize 回调%s被触发）\n", out_path,
			       cap->frame_count, cap->resize_seen ? "" : "未");
			rc = 0;
		}
		else
		{
			fprintf(stderr, "写 PNG 失败：%s\n", strerror(errno));
		}
	}

cleanup:
	if (instance)
	{
		if (connected)
			freerdp_disconnect(instance);
		free(cap ? cap->frame : NULL);
		if (context)
			freerdp_context_free(instance);
		freerdp_free(instance);
	}
	return rc;
}
