// The little of Tesseract that src/lib.rs calls, with no C++ exception let through.
#include <allheaders.h>
#include <tesseract/baseapi.h>
#include <tesseract/publictypes.h>

#include <cstring>
#include <filesystem>
#include <fstream>
#include <vector>

using tesseract::TessBaseAPI;

// Paths come in UTF-8, which Windows' own open does not take.
static bool read_model(const char *name, std::vector<char> *data) {
  try {
    std::ifstream file(std::filesystem::u8path(name), std::ios::binary | std::ios::ate);
    if (!file) {
      return false;
    }
    auto size = file.tellg();
    if (size <= 0) {
      return false;
    }
    data->resize(static_cast<size_t>(size));
    file.seekg(0);
    return static_cast<bool>(file.read(data->data(), size));
  } catch (...) {
    return false;
  }
}

extern "C" {

// The models `names` ("rus+eng") in the folder `models`; null where one cannot be read.
void *dizzy_ocr_open(const char *models, const char *names) {
  TessBaseAPI *api = nullptr;
  try {
    // What they say of a page as they read it goes nowhere.
    setMsgSeverity(L_SEVERITY_NONE);
    api = new TessBaseAPI();
#ifdef _WIN32
    api->SetVariable("debug_file", "nul");
#else
    api->SetVariable("debug_file", "/dev/null");
#endif
    if (api->Init(models, 0, names, tesseract::OEM_LSTM_ONLY, nullptr, 0, nullptr, nullptr,
                  false, read_model) != 0) {
      delete api;
      return nullptr;
    }
    api->SetPageSegMode(tesseract::PSM_AUTO);
    return api;
  } catch (...) {
    delete api;
    return nullptr;
  }
}

// The text on a picture in shades of grey, a byte a pixel; null where reading it failed. For
// `dizzy_ocr_free_text`.
char *dizzy_ocr_read(void *engine, const unsigned char *grey, int width, int height, int dpi) {
  auto *api = static_cast<TessBaseAPI *>(engine);
  try {
    api->SetImage(grey, width, height, 1, width);
    api->SetSourceResolution(dpi);
    char *text = api->GetUTF8Text();
    api->Clear();
    return text;
  } catch (...) {
    return nullptr;
  }
}

void dizzy_ocr_free_text(char *text) { delete[] text; }

void dizzy_ocr_close(void *engine) { delete static_cast<TessBaseAPI *>(engine); }
}
