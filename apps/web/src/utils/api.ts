import { createClient } from "@fubbik/client";

import { apiOrigin } from "@/lib/api-origin";

export const api = createClient(apiOrigin(), { credentials: "include" });
