import { Link } from "react-router";
import React from "react";

import Container from "@/components/Container";
import LogoLightIcon from "@/assets/logo-light.svg";
import LogoDarkIcon from "@/assets/logo-dark.svg";

interface Props {
  logoHref?: string;
  actionElement?: React.ReactNode;
}

export default function SimpleNavbar({ logoHref, actionElement }: Props) {
  return (
    <div>
      <Container>
        <div className="pb-4 my-4 border-b border-b-800/20 isolate dark:border-b-slate-300/20">
          <div className="flex items-center justify-between">
            <Link to={logoHref ?? "/"} className="hidden h-[1.625rem] dark:inline-block">
              <img src={LogoDarkIcon} alt="" className="h-[1.625rem] dark:block hidden" />
              <img src={LogoLightIcon} alt="" className="h-[1.625rem] dark:hidden" />
            </Link>
            <div>{actionElement}</div>
          </div>
        </div>
      </Container>
    </div>
  );
}
