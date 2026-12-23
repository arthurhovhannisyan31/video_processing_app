# 08. File preview and download

**Depends on:** 01, 02, 03, 06

## Goal

Users and guests can play, seek in and download their source and output files. Browsers send the session or `access_token` cookie with `<video>` and download requests.

## Scope

- `GET /video/jobs/{id}/files/{kind}`, where `kind` is `source` or `output`
- Full responses (200) and single byte ranges (206), with `Accept-Ranges`, `Content-Range` and `Content-Length`
- Inline by default; `?download=true` sends an attachment
- Correctly encoded file names in `Content-Disposition`, including quotes and non-ASCII characters
- Output name: source name without extension, plus `_output` and the new extension
- `Cache-Control: private` and `X-Content-Type-Options: nosniff`
- Stream from storage without a temp file or loading it into memory

## Acceptance criteria

- [x] Start, middle, end and open-ended ranges return the right bytes
- [x] A range outside the file returns 416; several ranges return the full file
- [x] A missing output, a reservation and another owner's file return 404
- [x] An expired file returns 410
- [x] A row whose object is missing returns 500 and is logged as an error
- [x] Video responses aren't compressed

## Tests

- Each case above, comparing bytes with the fixture
- File names with quotes, line breaks and non-ASCII characters
