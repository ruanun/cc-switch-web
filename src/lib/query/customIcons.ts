import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { customIconsApi } from "@/lib/api/customIcons";
import { isWebMode } from "@/lib/webMode";

export const customIconKeys = {
  all: ["customIcons"] as const,
};

// get_custom_icons 未在 Web dispatch 注册（读写本机图标库）；Web 下「我的图标」区留空
export function useCustomIconsQuery() {
  return useQuery({
    queryKey: customIconKeys.all,
    queryFn: () => customIconsApi.list(),
    enabled: !isWebMode(),
  });
}

export function useAddCustomIconMutation() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ name, data }: { name: string; data: string }) =>
      customIconsApi.add(name, data),
    onSuccess: () =>
      queryClient.invalidateQueries({ queryKey: customIconKeys.all }),
  });
}

export function useRenameCustomIconMutation() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ id, name }: { id: string; name: string }) =>
      customIconsApi.rename(id, name),
    onSuccess: () =>
      queryClient.invalidateQueries({ queryKey: customIconKeys.all }),
  });
}

export function useDeleteCustomIconMutation() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (id: string) => customIconsApi.remove(id),
    onSuccess: () =>
      queryClient.invalidateQueries({ queryKey: customIconKeys.all }),
  });
}
