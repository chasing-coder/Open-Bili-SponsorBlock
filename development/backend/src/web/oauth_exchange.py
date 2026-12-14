import json
import sys
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import HTTPRedirectHandler, Request, build_opener


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def request_json(opener, url, headers, data=None):
    request = Request(url, data=data, headers={"Accept": "application/json", "User-Agent": "OBSB", **headers})
    with opener.open(request, timeout=10) as response:
        return json.load(response)


def exchange(job):
    opener = build_opener(NoRedirect())
    providers = {
        "github": ("https://github.com/login/oauth/access_token", "https://api.github.com/user"),
        "google": ("https://oauth2.googleapis.com/token", "https://openidconnect.googleapis.com/v1/userinfo"),
    }
    token_url, user_url = providers[job["provider"]]
    params = {key: job[key] for key in ("client_id", "client_secret", "code", "code_verifier", "redirect_uri")}
    params["grant_type"] = "authorization_code"
    token = request_json(opener, token_url, {"Content-Type": "application/x-www-form-urlencoded"}, urlencode(params).encode())
    access = token.get("access_token")
    if not isinstance(access, str) or not access:
        raise ValueError("OAuth exchange rejected")
    profile = request_json(opener, user_url, {"Authorization": "Bearer " + access})
    if job["provider"] == "github":
        if not isinstance(profile.get("id"), int):
            raise ValueError("missing GitHub account ID")
        return {"subject": str(profile["id"]), "name": profile.get("name") or profile.get("login") or "GitHub"}
    if not isinstance(profile.get("sub"), str) or not profile["sub"]:
        raise ValueError("missing Google account subject")
    return {"subject": profile["sub"], "name": profile.get("name") or "Google"}


try:
    print(json.dumps(exchange(json.load(sys.stdin))))
except HTTPError as error:
    print(json.dumps({"error": f"OAuth provider returned HTTP {error.code}"}))
except Exception:
    print(json.dumps({"error": "OAuth exchange failed"}))
