// 交叉核对：用 FreeRDP 真正的解码函数跑同一份光标数据，
// 导出 BGRA 结果供 Rust 侧比对（见 cursor.rs 的 tests::matches_freerdp_reference）。
#include <freerdp/codec/color.h>
#include <freerdp/graphics.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void dump(const char* name, const uint8_t* bmp, int w, int h)
{
	printf("=== %s\n", name);
	for (int y = 0; y < h; y++)
	{
		for (int x = 0; x < w; x++)
		{
			const uint8_t* p = &bmp[(y * w + x) * 4];
			// 打印成 Rust 侧好比的顺序：R G B A
			printf("%02x%02x%02x%02x ", p[2], p[1], p[0], p[3]);
		}
		printf("\n");
	}
}

int main(void)
{
	const uint32_t format = PIXEL_FORMAT_BGRA32;
	gdiPalette palette = { 0 };
	// FreeRDP 要求非空 palette，1bpp 路径用不到它
	palette.format = PIXEL_FORMAT_BGRA32;

	// ---- 用例1：32bpp 2x2，掩码自下而上 ----
	{
		const uint16_t w = 2, h = 2;
		const uint8_t red[4] = { 0x00, 0x00, 0xFF, 0xFF };
		const uint8_t blue[4] = { 0xFF, 0x00, 0x00, 0xFF };
		uint8_t xor[16];
		memcpy(&xor[0], blue, 4);
		memcpy(&xor[4], blue, 4);
		memcpy(&xor[8], red, 4);
		memcpy(&xor[12], red, 4);

		uint8_t* bmp = calloc(w * 4, h);
		BOOL ok = freerdp_image_copy_from_pointer_data(bmp, format, 0, 0, 0, w, h, xor,
		                                                sizeof(xor), NULL, 0, 32, &palette);
		printf("case32 ok=%d\n", ok);
		dump("case32", bmp, w, h);
		free(bmp);
	}

	// ---- 用例2：24bpp 3x2，奇数宽度触发行尾补 2 字节 ----
	{
		const uint16_t w = 3, h = 2;
		const uint8_t green[3] = { 0x00, 0xFF, 0x00 };
		const uint8_t red[3] = { 0x00, 0x00, 0xFF };
		uint8_t xor[20] = { 0 };
		for (int i = 0; i < 3; i++)
			memcpy(&xor[i * 3], green, 3); // 掩码第 0 行 = 位图最下一行
		for (int i = 0; i < 3; i++)
			memcpy(&xor[10 + i * 3], red, 3); // 掩码第 1 行 = 位图最上一行

		uint8_t* bmp = calloc(w * 4, h);
		BOOL ok = freerdp_image_copy_from_pointer_data(bmp, format, 0, 0, 0, w, h, xor,
		                                                sizeof(xor), NULL, 0, 24, &palette);
		printf("case24 ok=%d\n", ok);
		dump("case24", bmp, w, h);
		free(bmp);
	}

	// ---- 用例3：1bpp 2x2，自上而下 ----
	{
		const uint16_t w = 2, h = 2;
		const uint8_t xor[4] = { 0xC0, 0, 0x40, 0 };
		const uint8_t and[4] = { 0, 0, 0, 0 };

		uint8_t* bmp = calloc(w * 4, h);
		BOOL ok = freerdp_image_copy_from_pointer_data(bmp, format, 0, 0, 0, w, h, xor,
		                                                sizeof(xor), and, sizeof(and), 1,
		                                                &palette);
		printf("case1 ok=%d\n", ok);
		dump("case1", bmp, w, h);
		free(bmp);
	}

	return 0;
}