#include <fcntl.h>
#include <gphoto2/gphoto2.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef struct OffloadGpCamera {
    GPContext *ctx;
    Camera *camera;
} OffloadGpCamera;

typedef void (*OffloadGpDetectCb)(const char *model, const char *port, void *user_data);
typedef void (*OffloadGpFileCb)(
    const char *folder,
    const char *name,
    uint64_t size,
    int64_t mtime,
    void *user_data
);

int offload_gp_is_busy_error(int rc) {
    return rc == GP_ERROR_IO_USB_CLAIM || rc == GP_ERROR_IO_LOCK;
}

const char *offload_gp_result_as_string(int rc) {
    return gp_result_as_string(rc);
}

int offload_gp_autodetect(OffloadGpDetectCb cb, void *user_data) {
    GPContext *ctx = gp_context_new();
    CameraList *list = NULL;
    int rc = gp_list_new(&list);
    if (rc < GP_OK) {
        gp_context_unref(ctx);
        return rc;
    }

    rc = gp_camera_autodetect(list, ctx);
    if (rc >= GP_OK) {
        int count = gp_list_count(list);
        for (int i = 0; i < count; i++) {
            const char *model = NULL;
            const char *port = NULL;
            if (gp_list_get_name(list, i, &model) >= GP_OK &&
                gp_list_get_value(list, i, &port) >= GP_OK &&
                model != NULL && port != NULL && cb != NULL) {
                cb(model, port, user_data);
            }
        }
    }

    gp_list_free(list);
    gp_context_unref(ctx);
    return rc;
}

int offload_gp_open(const char *model, const char *port, OffloadGpCamera **out_cam) {
    if (!out_cam) {
        return GP_ERROR_BAD_PARAMETERS;
    }
    *out_cam = NULL;

    GPContext *ctx = gp_context_new();
    Camera *camera = NULL;
    int rc = gp_camera_new(&camera);
    if (rc < GP_OK) {
        gp_context_unref(ctx);
        return rc;
    }

    if (port && port[0] != '\0') {
        GPPortInfoList *port_list = NULL;
        rc = gp_port_info_list_new(&port_list);
        if (rc >= GP_OK) {
            rc = gp_port_info_list_load(port_list);
        }
        if (rc >= GP_OK) {
            int idx = gp_port_info_list_lookup_path(port_list, port);
            if (idx >= 0) {
                GPPortInfo info;
                rc = gp_port_info_list_get_info(port_list, idx, &info);
                if (rc >= GP_OK) {
                    rc = gp_camera_set_port_info(camera, info);
                }
            }
        }
        if (port_list) {
            gp_port_info_list_free(port_list);
        }
        if (rc < GP_OK) {
            gp_camera_unref(camera);
            gp_context_unref(ctx);
            return rc;
        }
    }

    if (model && model[0] != '\0') {
        CameraAbilitiesList *abilities = NULL;
        rc = gp_abilities_list_new(&abilities);
        if (rc >= GP_OK) {
            rc = gp_abilities_list_load(abilities, ctx);
        }
        if (rc >= GP_OK) {
            int idx = gp_abilities_list_lookup_model(abilities, model);
            if (idx >= 0) {
                CameraAbilities a;
                rc = gp_abilities_list_get_abilities(abilities, idx, &a);
                if (rc >= GP_OK) {
                    rc = gp_camera_set_abilities(camera, a);
                }
            }
        }
        if (abilities) {
            gp_abilities_list_free(abilities);
        }
        if (rc < GP_OK) {
            gp_camera_unref(camera);
            gp_context_unref(ctx);
            return rc;
        }
    }

    rc = gp_camera_init(camera, ctx);
    if (rc < GP_OK) {
        gp_camera_unref(camera);
        gp_context_unref(ctx);
        return rc;
    }

    OffloadGpCamera *handle = (OffloadGpCamera *)malloc(sizeof(OffloadGpCamera));
    if (!handle) {
        gp_camera_exit(camera, ctx);
        gp_camera_unref(camera);
        gp_context_unref(ctx);
        return GP_ERROR_NO_MEMORY;
    }
    handle->ctx = ctx;
    handle->camera = camera;
    *out_cam = handle;
    return GP_OK;
}

void offload_gp_close(OffloadGpCamera *cam) {
    if (!cam) {
        return;
    }
    if (cam->camera) {
        gp_camera_exit(cam->camera, cam->ctx);
        gp_camera_unref(cam->camera);
    }
    if (cam->ctx) {
        gp_context_unref(cam->ctx);
    }
    free(cam);
}

static int walk_folder(
    OffloadGpCamera *cam,
    const char *folder,
    OffloadGpFileCb cb,
    void *user_data,
    int depth
) {
    if (depth > 16) {
        return GP_OK;
    }

    CameraList *files = NULL;
    int rc = gp_list_new(&files);
    if (rc < GP_OK) {
        return rc;
    }
    rc = gp_camera_folder_list_files(cam->camera, folder, files, cam->ctx);
    if (rc >= GP_OK) {
        int count = gp_list_count(files);
        for (int i = 0; i < count; i++) {
            const char *name = NULL;
            if (gp_list_get_name(files, i, &name) < GP_OK || !name) {
                continue;
            }
            uint64_t size = 0;
            int64_t mtime = 0;
            CameraFileInfo info;
            memset(&info, 0, sizeof(info));
            if (gp_camera_file_get_info(cam->camera, folder, name, &info, cam->ctx) >= GP_OK) {
                if (info.file.fields & GP_FILE_INFO_SIZE) {
                    size = (uint64_t)info.file.size;
                }
                if (info.file.fields & GP_FILE_INFO_MTIME) {
                    mtime = (int64_t)info.file.mtime;
                }
            }
            if (cb) {
                cb(folder, name, size, mtime, user_data);
            }
        }
    }
    gp_list_free(files);
    if (rc < GP_OK) {
        return rc;
    }

    CameraList *folders = NULL;
    rc = gp_list_new(&folders);
    if (rc < GP_OK) {
        return rc;
    }
    rc = gp_camera_folder_list_folders(cam->camera, folder, folders, cam->ctx);
    if (rc >= GP_OK) {
        int count = gp_list_count(folders);
        for (int i = 0; i < count; i++) {
            const char *sub = NULL;
            if (gp_list_get_name(folders, i, &sub) < GP_OK || !sub || sub[0] == '\0') {
                continue;
            }
            size_t base_len = strlen(folder);
            int needs_slash = (base_len == 0 || folder[base_len - 1] != '/');
            size_t next_len = base_len + (needs_slash ? 1 : 0) + strlen(sub) + 1;
            char *next = (char *)malloc(next_len);
            if (!next) {
                gp_list_free(folders);
                return GP_ERROR_NO_MEMORY;
            }
            strcpy(next, folder);
            if (needs_slash) {
                strcat(next, "/");
            }
            strcat(next, sub);
            rc = walk_folder(cam, next, cb, user_data, depth + 1);
            free(next);
            if (rc < GP_OK) {
                gp_list_free(folders);
                return rc;
            }
        }
    }
    gp_list_free(folders);
    return rc;
}

int offload_gp_list_files(OffloadGpCamera *cam, OffloadGpFileCb cb, void *user_data) {
    if (!cam || !cam->camera) {
        return GP_ERROR_BAD_PARAMETERS;
    }
    return walk_folder(cam, "/", cb, user_data, 0);
}

int offload_gp_get_preview(
    OffloadGpCamera *cam,
    const char *folder,
    const char *name,
    uint8_t **out_data,
    size_t *out_len
) {
    if (!cam || !cam->camera || !folder || !name || !out_data || !out_len) {
        return GP_ERROR_BAD_PARAMETERS;
    }
    *out_data = NULL;
    *out_len = 0;

    CameraFile *file = NULL;
    int rc = gp_file_new(&file);
    if (rc < GP_OK) {
        return rc;
    }

    rc = gp_camera_file_get(cam->camera, folder, name, GP_FILE_TYPE_PREVIEW, file, cam->ctx);
    if (rc >= GP_OK) {
        const char *data = NULL;
        unsigned long size = 0;
        rc = gp_file_get_data_and_size(file, &data, &size);
        if (rc >= GP_OK && data && size > 0) {
            uint8_t *copy = (uint8_t *)malloc((size_t)size);
            if (!copy) {
                rc = GP_ERROR_NO_MEMORY;
            } else {
                memcpy(copy, data, (size_t)size);
                *out_data = copy;
                *out_len = (size_t)size;
            }
        }
    }

    gp_file_free(file);
    return rc;
}

void offload_gp_free_buffer(uint8_t *ptr) {
    free(ptr);
}

int offload_gp_get_file_to_path(
    OffloadGpCamera *cam,
    const char *folder,
    const char *name,
    const char *dest_path
) {
    if (!cam || !cam->camera || !folder || !name || !dest_path) {
        return GP_ERROR_BAD_PARAMETERS;
    }

    int fd = open(dest_path, O_CREAT | O_WRONLY | O_TRUNC, 0600);
    if (fd < 0) {
        return GP_ERROR_IO;
    }

    CameraFile *file = NULL;
    /* gp_file_new_from_fd takes ownership of fd on success. */
    int rc = gp_file_new_from_fd(&file, fd);
    if (rc < GP_OK) {
        close(fd);
        return rc;
    }

    rc = gp_camera_file_get(cam->camera, folder, name, GP_FILE_TYPE_NORMAL, file, cam->ctx);
    gp_file_free(file);
    return rc;
}

int offload_gp_delete_file(OffloadGpCamera *cam, const char *folder, const char *name) {
    if (!cam || !cam->camera || !folder || !name) {
        return GP_ERROR_BAD_PARAMETERS;
    }
    return gp_camera_file_delete(cam->camera, folder, name, cam->ctx);
}
