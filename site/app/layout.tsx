import type { Metadata } from "next";
import { Geist, Geist_Mono } from "next/font/google";
import { headers } from "next/headers";
import "./globals.css";
import "./site-design.css";
import "./blueberry-theme.css";

const geistSans = Geist({
  variable: "--font-geist-sans",
  subsets: ["latin", "cyrillic"],
});

const geistMono = Geist_Mono({
  variable: "--font-geist-mono",
  subsets: ["latin", "cyrillic"],
});

const description =
  "Диктуйте сообщения и заметки по-русски или по-английски. PTT2me распознаёт речь на вашем Mac с помощью GigaAM v4, без интернета и аккаунта.";

export async function generateMetadata(): Promise<Metadata> {
  const requestHeaders = await headers();
  const host = requestHeaders.get("host") ?? "localhost";
  const protocol = host.startsWith("localhost") ? "http" : "https";
  const origin = `${protocol}://${host}`;

  return {
    metadataBase: new URL(origin),
    title: "PTT2me — локальная диктовка для macOS",
    description,
    openGraph: {
      type: "website",
      locale: "ru_RU",
      title: "PTT2me — локальная диктовка для macOS",
      description,
      images: [
        {
          url: "/og.png",
          width: 1200,
          height: 630,
          alt: "PTT2me — локальная диктовка для macOS",
        },
      ],
    },
    twitter: {
      card: "summary_large_image",
      title: "PTT2me — локальная диктовка для macOS",
      description,
      images: ["/og.png"],
    },
    icons: {
      icon: "/favicon.svg",
      shortcut: "/favicon.svg",
    },
  };
}

export default function RootLayout({
  children,
}: Readonly<{
  children: React.ReactNode;
}>) {
  return (
    <html lang="ru">
      <body
        className={`${geistSans.variable} ${geistMono.variable} antialiased`}
      >
        {children}
      </body>
    </html>
  );
}
