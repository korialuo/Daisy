/*
 * FreeRDP 静态库链接冒烟测试
 *
 * 目的：验证静态库能被正常链接、无缺失符号，并且 settings 生命周期可用。
 * 不建立网络连接——连接真实主机是下一步（S1-6）的事。
 *
 * 构建见同目录 build.sh
 */

#include <stdio.h>
#include <freerdp/freerdp.h>
#include <freerdp/settings.h>
#include <freerdp/version.h>

int main(void)
{
	rdpSettings* settings = NULL;
	UINT32 w = 0;
	UINT32 h = 0;

	int major = 0;
	int minor = 0;
	int revision = 0;

	printf("FreeRDP version : %s\n", freerdp_get_version_string());
	freerdp_get_version(&major, &minor, &revision);
	printf("version number  : %d.%d.%d\n", major, minor, revision);

	settings = freerdp_settings_new(0);
	if (!settings)
	{
		fprintf(stderr, "FAIL: freerdp_settings_new returned NULL\n");
		return 1;
	}

	if (!freerdp_settings_set_uint32(settings, FreeRDP_DesktopWidth, 1920) ||
	    !freerdp_settings_set_uint32(settings, FreeRDP_DesktopHeight, 1080))
	{
		fprintf(stderr, "FAIL: freerdp_settings_set_uint32 failed\n");
		freerdp_settings_free(settings);
		return 1;
	}

	w = freerdp_settings_get_uint32(settings, FreeRDP_DesktopWidth);
	h = freerdp_settings_get_uint32(settings, FreeRDP_DesktopHeight);
	printf("resolution      : %ux%u\n", w, h);

	if (w != 1920 || h != 1080)
	{
		fprintf(stderr, "FAIL: settings readback mismatch\n");
		freerdp_settings_free(settings);
		return 1;
	}

	freerdp_settings_free(settings);
	printf("OK: 静态库链接与 settings 往返均正常\n");
	return 0;
}
